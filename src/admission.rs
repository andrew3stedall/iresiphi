//! Run admission, resource accounting and bundle delivery (decision 13).
//!
//! The default profile is one active run per execution context, two execution
//! partitions, batches of at most `batch_rows`, and pull-based producers. Adapters
//! produce batches only when pulled and engine repartitioning is disabled, so no
//! producer queues more than [`QUEUED_BATCHES`] batches. These budgets are admission
//! choices, not a process RSS ceiling: the manifest reports tracked engine
//! reservations separately from measured peak RSS.
use crate::{
    cancel::Cancellation,
    engine::{RunReport, failed},
    model::*,
};
use datafusion::execution::memory_pool::{
    GreedyMemoryPool, MemoryPool, PeakRecordingPool, TrackConsumersPool,
};
use serde_json::{Value as JsonValue, json};
use std::{collections::BTreeMap, num::NonZeroUsize, sync::Arc, sync::atomic::AtomicBool};

pub(crate) const PARTITIONS: usize = 2;
pub(crate) const QUEUED_BATCHES: usize = 2;
/// Engine worker threads carry this name so their shutdown is observable.
pub(crate) const WORKER_THREAD: &str = "iresiphi-exec";

impl<T: Cancellation + ?Sized> Cancellation for &T {
    fn flag(&self) -> &AtomicBool {
        (**self).flag()
    }
    fn entered(&self, phase: crate::cancel::RunPhase) {
        (**self).entered(phase)
    }
}

pub(crate) fn engine_batch_rows(policy: &Policy) -> usize {
    policy.limits.batch_rows.max(1)
}
pub(crate) fn run_id() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}
fn admission(policy: &Policy) -> serde_json::Value {
    json!({"active_runs_per_context":1,"partitions":PARTITIONS,"batch_rows":engine_batch_rows(policy),
        "queued_batches_per_producer":QUEUED_BATCHES,"producer_model":"pull","spill":false})
}
/// The report for an attempt refused because the context already has an active run.
pub(crate) fn busy(policy: &Policy) -> RunReport {
    let mut report = failed(
        run_id(),
        Error::new(
            "RUN_BUSY",
            "admission",
            "execution context already has an active run",
        ),
        std::time::Instant::now(),
    );
    report.manifest["limits"] = json!(policy.limits);
    report.manifest["admission"] = admission(policy);
    report
}

/// Peak resident set size of this process, where the platform reports it.
fn peak_rss() -> serde_json::Value {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                let kib = line.strip_prefix("VmHWM:")?.trim().strip_suffix("kB")?;
                kib.trim().parse::<u64>().ok()
            })
        })
        .map(|kib| {
            json!({"bytes":kib * 1024,"source":"/proc/self/status VmHWM",
                "scope":"process lifetime high-water mark; includes allocations outside run accounting"})
        })
        .unwrap_or_else(|| json!({"status":"unknown","reason":"peak RSS is not measurable here"}))
}

/// Byte count of a serialization without materializing it.
struct Counter(usize);
impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Measure serialized transport size without allocating a second copy of it.
pub(crate) fn serialized_size<T: serde::Serialize + ?Sized>(
    value: &T,
) -> serde_json::Result<usize> {
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

/// Compact JSON length of one evidence record, the unit of a Python evidence
/// batch's byte budget: `serde_json::to_string(value)?.len()` without building
/// the text. A record that cannot be measured is an error, never 0 bytes, so
/// the budget always holds. Only the Python binding batches evidence.
#[cfg(any(test, feature = "python"))]
pub(crate) fn evidence_size(value: &serde_json::Value) -> Result<usize> {
    let (base, extra) = json_size_fast(value);
    // Every byte of `base` corresponds to strictly more than one byte of live
    // storage owned disjointly by `value`, so `base` cannot wrap `usize`. Every
    // escaped byte adds at most 5 extra bytes (`\u00xx`), so whenever
    // `base <= usize::MAX / 6`, neither `extra` nor `base + extra` can overflow
    // `usize`. Larger trees fall back to exact `u128` arithmetic.
    if base <= usize::MAX / 6 {
        Ok(base + extra)
    } else {
        measured(usize::try_from(json_size_u128(value)))
    }
}

/// A batch size, or the named error for a record that could not be measured.
#[cfg(any(test, feature = "python"))]
fn measured<E>(size: std::result::Result<usize, E>) -> Result<usize> {
    size.map_err(|_| {
        Error::new(
            "INTERNAL_ERROR",
            "python",
            "an evidence record could not be measured for its batch byte limit",
        )
        .with_check("budget")
    })
}

#[cfg(any(test, feature = "python"))]
#[inline]
fn json_size_fast(value: &serde_json::Value) -> (usize, usize) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("popcnt")
        {
            // SAFETY: AVX2 and POPCNT were just confirmed via runtime CPUID check.
            return unsafe { json_size_avx2(value) };
        }
        json_size_sse2(value)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        json_size_portable(value)
    }
}

/// Exact `u128` fallback for trees whose unescaped JSON size exceeds `usize::MAX / 6`.
#[cfg(any(test, feature = "python"))]
#[cold]
fn json_size_u128(value: &serde_json::Value) -> u128 {
    use serde_json::Value;
    match value {
        Value::Null | Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        // With arbitrary_precision, as_str is the text serde_json writes.
        Value::Number(number) => number.as_str().len() as u128,
        Value::String(text) => {
            text.len() as u128
                + 2
                + text
                    .as_bytes()
                    .iter()
                    .map(|&byte| ESCAPE_EXTRA[byte as usize] as u128)
                    .sum::<u128>()
        }
        Value::Array(items) => {
            2 + items.len().saturating_sub(1) as u128
                + items.iter().map(json_size_u128).sum::<u128>()
        }
        Value::Object(fields) => {
            2 + fields.len().saturating_sub(1) as u128
                + fields
                    .iter()
                    .map(|(key, item)| {
                        key.len() as u128
                            + 3
                            + key
                                .as_bytes()
                                .iter()
                                .map(|&byte| ESCAPE_EXTRA[byte as usize] as u128)
                                .sum::<u128>()
                            + json_size_u128(item)
                    })
                    .sum::<u128>()
        }
    }
}

/// Extra bytes per encoded byte.
#[cfg(any(test, feature = "python"))]
const ESCAPE_EXTRA: [u8; 256] = {
    let mut extra = [0; 256];
    let mut byte = 0;
    while byte < extra.len() {
        extra[byte] = match byte as u8 {
            b'"' | b'\\' | b'\x08' | b'\t' | b'\n' | b'\x0c' | b'\r' => 1,
            0..=0x1f => 5,
            _ => 0,
        };
        byte += 1;
    }
    extra
};

/// Sum escape costs for a short byte slice using the cost table.
#[cfg(any(test, feature = "python"))]
#[inline]
fn escape_extra_scalar(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .map(|&byte| ESCAPE_EXTRA[byte as usize] as usize)
        .sum()
}

/// SWAR check for whether any of the 8 bytes in `word` needs JSON escaping
/// (`< 0x20`, `"` or `\`). Non-ASCII bytes (`>= 0x80`) never set bits.
#[cfg(any(test, feature = "python"))]
#[inline(always)]
fn escape_bits_u64(word: u64) -> u64 {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let ctrl = word.wrapping_sub(0x2020_2020_2020_2020) & !word;
    let q = word ^ 0x2222_2222_2222_2222;
    let quote = q.wrapping_sub(LO) & !q;
    let s = word ^ 0x5c5c_5c5c_5c5c_5c5c;
    let slash = s.wrapping_sub(LO) & !s;
    (ctrl | quote | slash) & HI
}

/// Short-string escape extra using SWAR `u64` loads (no SIMD required).
#[cfg(any(test, feature = "python"))]
#[inline(always)]
fn short_escape_extra_swar(bytes: &[u8]) -> usize {
    let len = bytes.len();
    if len >= 8 {
        let w0 = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
        let w1 = u64::from_ne_bytes(bytes[len - 8..].try_into().unwrap());
        if (escape_bits_u64(w0) | escape_bits_u64(w1)) == 0 {
            return 0;
        }
        return escape_extra_scalar(bytes);
    }
    if len >= 4 {
        let lo = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
        let hi = u32::from_ne_bytes(bytes[len - 4..].try_into().unwrap()) as u64;
        if escape_bits_u64(lo | (hi << 32)) == 0 {
            return 0;
        }
        return escape_extra_scalar(bytes);
    }
    match len {
        0 => 0,
        1 => ESCAPE_EXTRA[bytes[0] as usize] as usize,
        2 => ESCAPE_EXTRA[bytes[0] as usize] as usize + ESCAPE_EXTRA[bytes[1] as usize] as usize,
        _ => {
            ESCAPE_EXTRA[bytes[0] as usize] as usize
                + ESCAPE_EXTRA[bytes[1] as usize] as usize
                + ESCAPE_EXTRA[bytes[2] as usize] as usize
        }
    }
}

/// Portable JSON tree walker and escape counter for non-x86_64 hosts (and tests).
#[cfg(any(test, feature = "python"))]
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline]
fn escape_extra_portable(bytes: &[u8]) -> usize {
    let len = bytes.len();
    if len < 16 {
        return short_escape_extra_swar(bytes);
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    let mut extra = 0usize;
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk);
        if escape_bits_u64(word) != 0 {
            extra += escape_extra_scalar(chunk);
        }
    }
    if !tail.is_empty() {
        let last = u64::from_ne_bytes(bytes[len - 8..].try_into().unwrap());
        if escape_bits_u64(last) != 0 {
            extra += escape_extra_scalar(tail);
        }
    }
    extra
}

#[cfg(any(test, feature = "python"))]
macro_rules! define_json_walker {
    ($(#[$attr:meta])* $entry:ident, $array:ident, $object:ident, $escape:ident) => {
        $(#[$attr])*
        fn $entry(value: &serde_json::Value) -> (usize, usize) {
            match value {
                serde_json::Value::Null | serde_json::Value::Bool(true) => (4, 0),
                serde_json::Value::Bool(false) => (5, 0),
                // With arbitrary_precision, as_str is the text serde_json writes.
                serde_json::Value::Number(number) => (number.as_str().len(), 0),
                serde_json::Value::String(text) => (2 + text.len(), $escape(text.as_bytes())),
                serde_json::Value::Array(items) => $array(items),
                serde_json::Value::Object(fields) => $object(fields),
            }
        }

        $(#[$attr])*
        fn $array(items: &[serde_json::Value]) -> (usize, usize) {
            let len = items.len();
            if len == 0 {
                return (2, 0);
            }
            let mut base = 1 + len;
            let mut extra = 0usize;
            for item in items {
                match item {
                    serde_json::Value::Null | serde_json::Value::Bool(true) => {
                        base = base.wrapping_add(4);
                    }
                    serde_json::Value::Bool(false) => base = base.wrapping_add(5),
                    serde_json::Value::Number(number) => {
                        base = base.wrapping_add(number.as_str().len());
                    }
                    serde_json::Value::String(text) => {
                        base = base.wrapping_add(2).wrapping_add(text.len());
                        extra = extra.wrapping_add($escape(text.as_bytes()));
                    }
                    serde_json::Value::Array(nested) => {
                        let (b, e) = $array(nested);
                        base = base.wrapping_add(b);
                        extra = extra.wrapping_add(e);
                    }
                    serde_json::Value::Object(nested) => {
                        let (b, e) = $object(nested);
                        base = base.wrapping_add(b);
                        extra = extra.wrapping_add(e);
                    }
                }
            }
            (base, extra)
        }

        $(#[$attr])*
        fn $object(fields: &serde_json::Map<String, serde_json::Value>) -> (usize, usize) {
            let len = fields.len();
            if len == 0 {
                return (2, 0);
            }
            // 2 braces + (len - 1) commas + len colons + 2*len key quotes = 1 + 4*len.
            let mut base = 1 + (len << 2);
            let mut extra = 0usize;
            for (key, item) in fields {
                base = base.wrapping_add(key.len());
                extra = extra.wrapping_add($escape(key.as_bytes()));
                match item {
                    serde_json::Value::Null | serde_json::Value::Bool(true) => {
                        base = base.wrapping_add(4);
                    }
                    serde_json::Value::Bool(false) => base = base.wrapping_add(5),
                    serde_json::Value::Number(number) => {
                        base = base.wrapping_add(number.as_str().len());
                    }
                    serde_json::Value::String(text) => {
                        base = base.wrapping_add(2).wrapping_add(text.len());
                        extra = extra.wrapping_add($escape(text.as_bytes()));
                    }
                    serde_json::Value::Array(nested) => {
                        let (b, e) = $array(nested);
                        base = base.wrapping_add(b);
                        extra = extra.wrapping_add(e);
                    }
                    serde_json::Value::Object(nested) => {
                        let (b, e) = $object(nested);
                        base = base.wrapping_add(b);
                        extra = extra.wrapping_add(e);
                    }
                }
            }
            (base, extra)
        }
    };
}

#[cfg(any(test, feature = "python"))]
#[cfg(any(test, not(target_arch = "x86_64")))]
define_json_walker!(
    json_size_portable,
    json_array_portable,
    json_object_portable,
    escape_extra_portable
);

#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
define_json_walker!(
    json_size_sse2,
    json_array_sse2,
    json_object_sse2,
    escape_extra_sse2
);

/// Baseline SSE2 escape-extra counter for x86_64 CPUs without AVX2+POPCNT.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[inline]
fn escape_extra_sse2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    let len = bytes.len();
    if len < 16 {
        return short_escape_extra_swar(bytes);
    }

    // SAFETY: SSE2 is baseline on x86_64, and every load stays within `bytes[..len]`.
    unsafe {
        let p = bytes.as_ptr();
        let v1f = _mm_set1_epi8(0x1f);
        let vq = _mm_set1_epi8(b'"' as i8);
        let vs = _mm_set1_epi8(b'\\' as i8);
        let zero = _mm_setzero_si128();
        let v7 = _mm_set1_epi8(7);
        let v14 = _mm_set1_epi8(14);
        let v11 = _mm_set1_epi8(11);
        let v5 = _mm_set1_epi8(5);
        let v4 = _mm_set1_epi8(4);

        let count_block = |v: __m128i, ctrl: __m128i, qb: __m128i| -> usize {
            let in_8_13 = _mm_and_si128(_mm_cmpgt_epi8(v, v7), _mm_cmpgt_epi8(v14, v));
            let short = _mm_andnot_si128(_mm_cmpeq_epi8(v, v11), in_8_13);
            let cost = _mm_sub_epi8(
                _mm_sub_epi8(_mm_and_si128(ctrl, v5), _mm_and_si128(short, v4)),
                qb,
            );
            let sad = _mm_sad_epu8(cost, zero);
            let hi = _mm_srli_si128(sad, 8);
            (_mm_cvtsi128_si64(sad) + _mm_cvtsi128_si64(hi)) as usize
        };

        let mut offset = 0usize;
        let mut extra = 0usize;
        while offset + 32 <= len {
            let v0 = _mm_loadu_si128(p.add(offset).cast());
            let v1 = _mm_loadu_si128(p.add(offset + 16).cast());
            let ctrl0 = _mm_cmpeq_epi8(_mm_min_epu8(v0, v1f), v0);
            let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
            let ctrl1 = _mm_cmpeq_epi8(_mm_min_epu8(v1, v1f), v1);
            let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
            let any = _mm_or_si128(_mm_or_si128(ctrl0, qb0), _mm_or_si128(ctrl1, qb1));
            if _mm_movemask_epi8(any) != 0 {
                extra += count_block(v0, ctrl0, qb0) + count_block(v1, ctrl1, qb1);
            }
            offset += 32;
        }
        if offset + 16 <= len {
            let v0 = _mm_loadu_si128(p.add(offset).cast());
            let ctrl0 = _mm_cmpeq_epi8(_mm_min_epu8(v0, v1f), v0);
            let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
            if _mm_movemask_epi8(_mm_or_si128(ctrl0, qb0)) != 0 {
                extra += count_block(v0, ctrl0, qb0);
            }
            offset += 16;
        }
        if offset < len {
            let v = _mm_loadu_si128(p.add(len - 16).cast());
            let ctrl = _mm_cmpeq_epi8(_mm_min_epu8(v, v1f), v);
            let qb = _mm_or_si128(_mm_cmpeq_epi8(v, vq), _mm_cmpeq_epi8(v, vs));
            let overlap = 16 - (len - offset);
            if ((_mm_movemask_epi8(_mm_or_si128(ctrl, qb)) as u32) >> overlap) != 0 {
                extra += escape_extra_scalar(&bytes[offset..]);
            }
        }
        extra
    }
}

/// AVX2 + POPCNT tree walker and escape counter.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn json_size_avx2(value: &serde_json::Value) -> (usize, usize) {
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(true) => (4, 0),
        serde_json::Value::Bool(false) => (5, 0),
        // With arbitrary_precision, as_str is the text serde_json writes.
        serde_json::Value::Number(number) => (number.as_str().len(), 0),
        serde_json::Value::String(text) => {
            // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
            (2 + text.len(), unsafe {
                escape_extra_avx2(text.as_bytes())
            })
        }
        // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
        serde_json::Value::Array(items) => unsafe { json_array_avx2(items) },
        // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
        serde_json::Value::Object(fields) => unsafe { json_object_avx2(fields) },
    }
}

#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn json_array_avx2(items: &[serde_json::Value]) -> (usize, usize) {
    let len = items.len();
    if len == 0 {
        return (2, 0);
    }
    let mut base = 1 + len;
    let mut extra = 0usize;
    for item in items {
        match item {
            serde_json::Value::Null | serde_json::Value::Bool(true) => {
                base = base.wrapping_add(4);
            }
            serde_json::Value::Bool(false) => base = base.wrapping_add(5),
            serde_json::Value::Number(number) => {
                base = base.wrapping_add(number.as_str().len());
            }
            serde_json::Value::String(text) => {
                base = base.wrapping_add(2).wrapping_add(text.len());
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                extra = extra.wrapping_add(unsafe { escape_extra_avx2(text.as_bytes()) });
            }
            serde_json::Value::Array(nested) => {
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                let (b, e) = unsafe { json_array_avx2(nested) };
                base = base.wrapping_add(b);
                extra = extra.wrapping_add(e);
            }
            serde_json::Value::Object(nested) => {
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                let (b, e) = unsafe { json_object_avx2(nested) };
                base = base.wrapping_add(b);
                extra = extra.wrapping_add(e);
            }
        }
    }
    (base, extra)
}

#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
unsafe fn json_object_avx2(fields: &serde_json::Map<String, serde_json::Value>) -> (usize, usize) {
    let len = fields.len();
    if len == 0 {
        return (2, 0);
    }
    // 2 braces + (len - 1) commas + len colons + 2*len key quotes = 1 + 4*len.
    let mut base = 1 + (len << 2);
    let mut extra = 0usize;
    for (key, item) in fields {
        base = base.wrapping_add(key.len());
        // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
        extra = extra.wrapping_add(unsafe { escape_extra_avx2(key.as_bytes()) });
        match item {
            serde_json::Value::Null | serde_json::Value::Bool(true) => {
                base = base.wrapping_add(4);
            }
            serde_json::Value::Bool(false) => base = base.wrapping_add(5),
            serde_json::Value::Number(number) => {
                base = base.wrapping_add(number.as_str().len());
            }
            serde_json::Value::String(text) => {
                base = base.wrapping_add(2).wrapping_add(text.len());
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                extra = extra.wrapping_add(unsafe { escape_extra_avx2(text.as_bytes()) });
            }
            serde_json::Value::Array(nested) => {
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                let (b, e) = unsafe { json_array_avx2(nested) };
                base = base.wrapping_add(b);
                extra = extra.wrapping_add(e);
            }
            serde_json::Value::Object(nested) => {
                // SAFETY: Caller guaranteed AVX2 and POPCNT are available.
                let (b, e) = unsafe { json_object_avx2(nested) };
                base = base.wrapping_add(b);
                extra = extra.wrapping_add(e);
            }
        }
    }
    (base, extra)
}

/// Count exact escape extra bytes in a 128-bit vector for the byte lanes
/// selected by `keep` (a 16-bit mask). Kept out-of-line so the short-string
/// plain fast path stays tiny inside `json_object_avx2` and `json_array_avx2`.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
#[inline(never)]
unsafe fn count_m128_masked(
    v: std::arch::x86_64::__m128i,
    ctrl_nz: std::arch::x86_64::__m128i,
    qb: std::arch::x86_64::__m128i,
    keep: u32,
) -> usize {
    use std::arch::x86_64::*;

    let qb_mask = (_mm_movemask_epi8(qb) as u32) & keep;
    let non_ctrl = _mm_cmpeq_epi8(ctrl_nz, _mm_setzero_si128());
    let ctrl_mask = (!(_mm_movemask_epi8(non_ctrl) as u32)) & keep;
    // Short controls are 0x08..=0x0d except 0x0b; signed > 7 && < 14 isolates 8..=13.
    let in_8_13 = _mm_and_si128(
        _mm_cmpgt_epi8(v, _mm_set1_epi8(7)),
        _mm_cmpgt_epi8(_mm_set1_epi8(14), v),
    );
    let short = _mm_andnot_si128(_mm_cmpeq_epi8(v, _mm_set1_epi8(11)), in_8_13);
    let short_mask = (_mm_movemask_epi8(short) as u32) & keep;
    qb_mask.count_ones() as usize + 5 * ctrl_mask.count_ones() as usize
        - 4 * short_mask.count_ones() as usize
}

/// Count exact escape extra bytes in one 256-bit vector, shifting out `shift`
/// already-counted leading bytes (`0..=32`).
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
#[inline]
unsafe fn count_m256_shifted(
    v: std::arch::x86_64::__m256i,
    ctrl_nz: std::arch::x86_64::__m256i,
    qb: std::arch::x86_64::__m256i,
    shift: usize,
) -> usize {
    use std::arch::x86_64::*;

    let qb_mask = ((_mm256_movemask_epi8(qb) as u32) as u64) >> shift;
    let non_ctrl = _mm256_cmpeq_epi8(ctrl_nz, _mm256_setzero_si256());
    let ctrl_mask = ((!(_mm256_movemask_epi8(non_ctrl) as u32)) as u64) >> shift;
    let in_8_13 = _mm256_and_si256(
        _mm256_cmpgt_epi8(v, _mm256_set1_epi8(7)),
        _mm256_cmpgt_epi8(_mm256_set1_epi8(14), v),
    );
    let short = _mm256_andnot_si256(_mm256_cmpeq_epi8(v, _mm256_set1_epi8(11)), in_8_13);
    let short_mask = ((_mm256_movemask_epi8(short) as u32) as u64) >> shift;
    qb_mask.count_ones() as usize + 5 * ctrl_mask.count_ones() as usize
        - 4 * short_mask.count_ones() as usize
}

/// Compute per-byte escape extra (0, 1, or 5) for 32 bytes in AVX2 without branches.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn extra_vec_avx2(
    b: std::arch::x86_64::__m256i,
    v1f: std::arch::x86_64::__m256i,
    vq: std::arch::x86_64::__m256i,
    vs: std::arch::x86_64::__m256i,
    v0f: std::arch::x86_64::__m256i,
    v5: std::arch::x86_64::__m256i,
    lut4: std::arch::x86_64::__m256i,
) -> std::arch::x86_64::__m256i {
    use std::arch::x86_64::*;

    let ctrl = _mm256_cmpeq_epi8(_mm256_min_epu8(b, v1f), b);
    let qb = _mm256_or_si256(_mm256_cmpeq_epi8(b, vq), _mm256_cmpeq_epi8(b, vs));
    // Bytes in 0x00..=0x0f keep their low nibble; 0x10..=0x7f get 0xff (bit 7 set -> 0);
    // bytes >= 0x80 already have bit 7 set -> 0 in pshufb.
    let short_idx = _mm256_or_si256(b, _mm256_cmpgt_epi8(b, v0f));
    let short_disc = _mm256_shuffle_epi8(lut4, short_idx);
    // (ctrl ? 5 : 0) - (short_ctrl ? 4 : 0) - (qb ? -1 : 0).
    _mm256_sub_epi8(_mm256_sub_epi8(_mm256_and_si256(ctrl, v5), short_disc), qb)
}

/// Horizontal sum of 32 unsigned bytes in an AVX2 register.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn hsum_epu8_avx2(v: std::arch::x86_64::__m256i) -> usize {
    use std::arch::x86_64::*;

    let sad = _mm256_sad_epu8(v, _mm256_setzero_si256());
    let lo = _mm256_castsi256_si128(sad);
    let hi = _mm256_extracti128_si256(sad, 1);
    let sum128 = _mm_add_epi64(lo, hi);
    let top = _mm_srli_si128(sum128, 8);
    (_mm_cvtsi128_si64(sum128) + _mm_cvtsi128_si64(top)) as usize
}

/// Branchless AVX2 escape-extra loop for dense-escape / control-heavy slices
/// of length a multiple of 32 (`chunks_32 * 32` bytes).
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
unsafe fn count_dense_32s_avx2(mut p: *const u8, mut chunks: usize) -> usize {
    use std::arch::x86_64::*;

    let v1f = _mm256_set1_epi8(0x1f);
    let vq = _mm256_set1_epi8(b'"' as i8);
    let vs = _mm256_set1_epi8(b'\\' as i8);
    let v0f = _mm256_set1_epi8(0x0f);
    let v5 = _mm256_set1_epi8(5);
    let lut4 = _mm256_setr_epi8(
        0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 0, 4, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 0, 4, 4,
        0, 0,
    );
    let mut total = 0usize;
    // Each byte adds at most 5, so 50 chunks add at most 250 <= 255 per lane.
    while chunks > 0 {
        let batch = chunks.min(50);
        let mut acc = _mm256_setzero_si256();
        let mut i = 0usize;
        while i + 2 <= batch {
            // SAFETY: Caller guarantees `chunks * 32` readable bytes starting at `p`.
            let (b0, b1) = unsafe {
                (
                    _mm256_loadu_si256(p.cast()),
                    _mm256_loadu_si256(p.add(32).cast()),
                )
            };
            // SAFETY: AVX2 enabled on this function.
            let e0 = unsafe { extra_vec_avx2(b0, v1f, vq, vs, v0f, v5, lut4) };
            let e1 = unsafe { extra_vec_avx2(b1, v1f, vq, vs, v0f, v5, lut4) };
            acc = _mm256_add_epi8(acc, _mm256_add_epi8(e0, e1));
            // SAFETY: Advancing within the caller-guaranteed range.
            p = unsafe { p.add(64) };
            i += 2;
        }
        if i < batch {
            // SAFETY: Remaining chunk is within caller-guaranteed range.
            let b0 = unsafe { _mm256_loadu_si256(p.cast()) };
            // SAFETY: AVX2 enabled on this function.
            let e0 = unsafe { extra_vec_avx2(b0, v1f, vq, vs, v0f, v5, lut4) };
            acc = _mm256_add_epi8(acc, e0);
            // SAFETY: Advancing within the caller-guaranteed range.
            p = unsafe { p.add(32) };
        }
        // SAFETY: AVX2 enabled on this function.
        total += unsafe { hsum_epu8_avx2(acc) };
        chunks -= batch;
    }
    total
}

/// Fast AVX2+POPCNT escape-extra count: inlined short path (`< 16` bytes),
/// out-of-line medium 128-bit VEX path (`16..128` bytes, no YMM/vzeroupper),
/// and 256-bit AVX2 path (`>= 128` bytes).
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
#[inline]
unsafe fn escape_extra_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    let len = bytes.len();
    if len >= 16 {
        if len >= 128 {
            // SAFETY: Caller guaranteed AVX2 and POPCNT; len >= 128.
            return unsafe { escape_extra_long_avx2(bytes) };
        }
        // SAFETY: Caller guaranteed AVX2 and POPCNT; 16 <= len < 128.
        return unsafe { escape_extra_medium_avx2(bytes) };
    }
    let p = bytes.as_ptr();
    if len >= 8 {
        // SAFETY: len >= 8 so both 8-byte unaligned loads stay within `bytes[..len]`.
        let v = unsafe {
            let lo = _mm_loadl_epi64(p.cast());
            let hi = _mm_loadl_epi64(p.add(len - 8).cast());
            _mm_unpacklo_epi64(lo, hi)
        };
        let ctrl = _mm_subs_epu8(_mm_set1_epi8(0x20), v);
        let qb = _mm_or_si128(
            _mm_cmpeq_epi8(v, _mm_set1_epi8(b'"' as i8)),
            _mm_cmpeq_epi8(v, _mm_set1_epi8(b'\\' as i8)),
        );
        let any = _mm_or_si128(ctrl, qb);
        if _mm_testz_si128(any, any) != 0 {
            return 0;
        }
        let keep = 0x00ff_u32 | ((0xff00_u32 << (16 - len)) & 0xff00_u32);
        // SAFETY: Caller guaranteed AVX2 and POPCNT.
        return unsafe { count_m128_masked(v, ctrl, qb, keep) };
    }
    if len >= 4 {
        // SAFETY: len >= 4 so both 4-byte unaligned loads stay within `bytes[..len]`.
        let v = unsafe {
            let lo = _mm_cvtsi32_si128(p.cast::<i32>().read_unaligned());
            let both = _mm_insert_epi32(lo, p.add(len - 4).cast::<i32>().read_unaligned(), 1);
            _mm_unpacklo_epi64(both, both)
        };
        let ctrl = _mm_subs_epu8(_mm_set1_epi8(0x20), v);
        let qb = _mm_or_si128(
            _mm_cmpeq_epi8(v, _mm_set1_epi8(b'"' as i8)),
            _mm_cmpeq_epi8(v, _mm_set1_epi8(b'\\' as i8)),
        );
        let any = _mm_or_si128(ctrl, qb);
        if _mm_testz_si128(any, any) != 0 {
            return 0;
        }
        let keep = 0x0f_u32 | ((0xf0_u32 << (8 - len)) & 0xf0_u32);
        // SAFETY: Caller guaranteed AVX2 and POPCNT.
        return unsafe { count_m128_masked(v, ctrl, qb, keep) };
    }
    match len {
        0 => 0,
        1 => ESCAPE_EXTRA[bytes[0] as usize] as usize,
        2 => ESCAPE_EXTRA[bytes[0] as usize] as usize + ESCAPE_EXTRA[bytes[1] as usize] as usize,
        _ => {
            ESCAPE_EXTRA[bytes[0] as usize] as usize
                + ESCAPE_EXTRA[bytes[1] as usize] as usize
                + ESCAPE_EXTRA[bytes[2] as usize] as usize
        }
    }
}

/// Medium strings (`16 <= len < 128`) using 128-bit VEX XMM only, avoiding
/// 256-bit YMM transitions (`vzeroupper`) on evidence-sized strings (16..64 B).
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
#[inline(never)]
unsafe fn escape_extra_medium_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    let len = bytes.len();
    let p = bytes.as_ptr();
    let v20 = _mm_set1_epi8(0x20);
    let vq = _mm_set1_epi8(b'"' as i8);
    let vs = _mm_set1_epi8(b'\\' as i8);

    if len < 32 {
        // SAFETY: 16 <= len < 32 so [0..16] and [len-16..len] are within bounds.
        let (v0, v1) = unsafe {
            (
                _mm_loadu_si128(p.cast()),
                _mm_loadu_si128(p.add(len - 16).cast()),
            )
        };
        let ctrl0 = _mm_subs_epu8(v20, v0);
        let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
        let ctrl1 = _mm_subs_epu8(v20, v1);
        let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
        let any = _mm_or_si128(_mm_or_si128(ctrl0, qb0), _mm_or_si128(ctrl1, qb1));
        if _mm_testz_si128(any, any) != 0 {
            return 0;
        }
        let keep1 = (0xffff_u32 << (32 - len)) & 0xffff_u32;
        // SAFETY: Caller guaranteed AVX2 and POPCNT.
        return unsafe {
            count_m128_masked(v0, ctrl0, qb0, 0xffff) + count_m128_masked(v1, ctrl1, qb1, keep1)
        };
    }

    if len <= 64 {
        // SAFETY: 32 <= len <= 64 so all four 16-byte loads stay within bounds.
        let (v0, v1, v2, v3) = unsafe {
            (
                _mm_loadu_si128(p.cast()),
                _mm_loadu_si128(p.add(16).cast()),
                _mm_loadu_si128(p.add(len - 32).cast()),
                _mm_loadu_si128(p.add(len - 16).cast()),
            )
        };
        let ctrl0 = _mm_subs_epu8(v20, v0);
        let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
        let ctrl1 = _mm_subs_epu8(v20, v1);
        let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
        let ctrl2 = _mm_subs_epu8(v20, v2);
        let qb2 = _mm_or_si128(_mm_cmpeq_epi8(v2, vq), _mm_cmpeq_epi8(v2, vs));
        let ctrl3 = _mm_subs_epu8(v20, v3);
        let qb3 = _mm_or_si128(_mm_cmpeq_epi8(v3, vq), _mm_cmpeq_epi8(v3, vs));
        let any01 = _mm_or_si128(_mm_or_si128(ctrl0, qb0), _mm_or_si128(ctrl1, qb1));
        let any23 = _mm_or_si128(_mm_or_si128(ctrl2, qb2), _mm_or_si128(ctrl3, qb3));
        let any = _mm_or_si128(any01, any23);
        if _mm_testz_si128(any, any) != 0 {
            return 0;
        }
        // SAFETY: Caller guaranteed AVX2 and POPCNT.
        let mut extra = unsafe {
            count_m128_masked(v0, ctrl0, qb0, 0xffff) + count_m128_masked(v1, ctrl1, qb1, 0xffff)
        };
        if len > 48 {
            let keep2 = (0xffff_u32 << (64 - len)) & 0xffff_u32;
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe {
                count_m128_masked(v2, ctrl2, qb2, keep2) + count_m128_masked(v3, ctrl3, qb3, 0xffff)
            };
        } else {
            let keep3 = (0xffff_u32 << (48 - len)) & 0xffff_u32;
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe { count_m128_masked(v3, ctrl3, qb3, keep3) };
        }
        return extra;
    }

    // 65..=127 bytes: 32-byte XMM loop + overlapping 16-byte tail.
    let mut offset = 0usize;
    let mut extra = 0usize;
    while offset + 32 <= len {
        // SAFETY: offset + 32 <= len so both 16-byte loads stay within bounds.
        let (v0, v1) = unsafe {
            (
                _mm_loadu_si128(p.add(offset).cast()),
                _mm_loadu_si128(p.add(offset + 16).cast()),
            )
        };
        let ctrl0 = _mm_subs_epu8(v20, v0);
        let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
        let ctrl1 = _mm_subs_epu8(v20, v1);
        let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
        let any = _mm_or_si128(_mm_or_si128(ctrl0, qb0), _mm_or_si128(ctrl1, qb1));
        if _mm_testz_si128(any, any) == 0 {
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe {
                count_m128_masked(v0, ctrl0, qb0, 0xffff)
                    + count_m128_masked(v1, ctrl1, qb1, 0xffff)
            };
        }
        offset += 32;
    }
    let rem = len - offset;
    if rem > 16 {
        // SAFETY: offset + 16 < len and len >= 65 so both 16-byte loads stay in bounds.
        let (v0, v1) = unsafe {
            (
                _mm_loadu_si128(p.add(offset).cast()),
                _mm_loadu_si128(p.add(len - 16).cast()),
            )
        };
        let ctrl0 = _mm_subs_epu8(v20, v0);
        let qb0 = _mm_or_si128(_mm_cmpeq_epi8(v0, vq), _mm_cmpeq_epi8(v0, vs));
        let ctrl1 = _mm_subs_epu8(v20, v1);
        let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
        let any = _mm_or_si128(_mm_or_si128(ctrl0, qb0), _mm_or_si128(ctrl1, qb1));
        if _mm_testz_si128(any, any) == 0 {
            let keep1 = (0xffff_u32 << (32 - rem)) & 0xffff_u32;
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe {
                count_m128_masked(v0, ctrl0, qb0, 0xffff) + count_m128_masked(v1, ctrl1, qb1, keep1)
            };
        }
    } else if rem > 0 {
        // SAFETY: len >= 65 so [len-16..len] is within bounds.
        let v1 = unsafe { _mm_loadu_si128(p.add(len - 16).cast()) };
        let ctrl1 = _mm_subs_epu8(v20, v1);
        let qb1 = _mm_or_si128(_mm_cmpeq_epi8(v1, vq), _mm_cmpeq_epi8(v1, vs));
        let any = _mm_or_si128(ctrl1, qb1);
        if _mm_testz_si128(any, any) == 0 {
            let keep1 = (0xffff_u32 << (16 - rem)) & 0xffff_u32;
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe { count_m128_masked(v1, ctrl1, qb1, keep1) };
        }
    }
    extra
}

/// Long strings (`len >= 128`) under 256-bit AVX2 + POPCNT.
#[cfg(all(any(test, feature = "python"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2,popcnt")]
#[inline(never)]
unsafe fn escape_extra_long_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    let len = bytes.len();
    let p = bytes.as_ptr();
    let v20 = _mm256_set1_epi8(0x20);
    let vq = _mm256_set1_epi8(b'"' as i8);
    let vs = _mm256_set1_epi8(b'\\' as i8);

    let mut offset = 0usize;
    let mut extra = 0usize;
    // Fast 128-byte plain scan with minimal register pressure (only v20, vq, vs live).
    while offset + 128 <= len {
        // SAFETY: offset + 128 <= len so all four 32-byte loads stay within bounds.
        let (b0, b1, b2, b3) = unsafe {
            (
                _mm256_loadu_si256(p.add(offset).cast()),
                _mm256_loadu_si256(p.add(offset + 32).cast()),
                _mm256_loadu_si256(p.add(offset + 64).cast()),
                _mm256_loadu_si256(p.add(offset + 96).cast()),
            )
        };
        let a0 = _mm256_or_si256(
            _mm256_subs_epu8(v20, b0),
            _mm256_or_si256(_mm256_cmpeq_epi8(b0, vq), _mm256_cmpeq_epi8(b0, vs)),
        );
        let a1 = _mm256_or_si256(
            _mm256_subs_epu8(v20, b1),
            _mm256_or_si256(_mm256_cmpeq_epi8(b1, vq), _mm256_cmpeq_epi8(b1, vs)),
        );
        let a2 = _mm256_or_si256(
            _mm256_subs_epu8(v20, b2),
            _mm256_or_si256(_mm256_cmpeq_epi8(b2, vq), _mm256_cmpeq_epi8(b2, vs)),
        );
        let a3 = _mm256_or_si256(
            _mm256_subs_epu8(v20, b3),
            _mm256_or_si256(_mm256_cmpeq_epi8(b3, vq), _mm256_cmpeq_epi8(b3, vs)),
        );
        let any = _mm256_or_si256(_mm256_or_si256(a0, a1), _mm256_or_si256(a2, a3));
        if _mm256_testz_si256(any, any) == 0 {
            // SAFETY: offset + 128 <= len (4 chunks of 32 bytes).
            let block_extra = unsafe { count_dense_32s_avx2(p.add(offset), 4) };
            extra += block_extra;
            offset += 128;
            // Dense escapes in this block: switch to branchless accumulation for the rest.
            if block_extra > 2 {
                let rem_chunks = (len - offset) / 32;
                if rem_chunks > 0 {
                    // SAFETY: offset + rem_chunks * 32 <= len.
                    extra += unsafe { count_dense_32s_avx2(p.add(offset), rem_chunks) };
                    offset += rem_chunks * 32;
                }
                break;
            }
            continue;
        }
        offset += 128;
    }

    while offset + 64 <= len {
        // SAFETY: offset + 64 <= len so both 32-byte loads stay within bounds.
        let (b0, b1) = unsafe {
            (
                _mm256_loadu_si256(p.add(offset).cast()),
                _mm256_loadu_si256(p.add(offset + 32).cast()),
            )
        };
        let ctrl0 = _mm256_subs_epu8(v20, b0);
        let qb0 = _mm256_or_si256(_mm256_cmpeq_epi8(b0, vq), _mm256_cmpeq_epi8(b0, vs));
        let ctrl1 = _mm256_subs_epu8(v20, b1);
        let qb1 = _mm256_or_si256(_mm256_cmpeq_epi8(b1, vq), _mm256_cmpeq_epi8(b1, vs));
        let any = _mm256_or_si256(_mm256_or_si256(ctrl0, qb0), _mm256_or_si256(ctrl1, qb1));
        if _mm256_testz_si256(any, any) == 0 {
            // SAFETY: Caller guaranteed AVX2 and POPCNT.
            extra += unsafe {
                count_m256_shifted(b0, ctrl0, qb0, 0) + count_m256_shifted(b1, ctrl1, qb1, 0)
            };
        }
        offset += 64;
    }

    let rem = len - offset;
    if rem > 32 {
        // SAFETY: offset + 32 < len and len >= 128, so both 32-byte loads stay in bounds.
        let (v0, v1) = unsafe {
            (
                _mm256_loadu_si256(p.add(offset).cast()),
                _mm256_loadu_si256(p.add(len - 32).cast()),
            )
        };
        let ctrl0 = _mm256_subs_epu8(v20, v0);
        let qb0 = _mm256_or_si256(_mm256_cmpeq_epi8(v0, vq), _mm256_cmpeq_epi8(v0, vs));
        let ctrl1 = _mm256_subs_epu8(v20, v1);
        let qb1 = _mm256_or_si256(_mm256_cmpeq_epi8(v1, vq), _mm256_cmpeq_epi8(v1, vs));
        let any = _mm256_or_si256(_mm256_or_si256(ctrl0, qb0), _mm256_or_si256(ctrl1, qb1));
        if _mm256_testz_si256(any, any) == 0 {
            // SAFETY: Caller guaranteed AVX2 and POPCNT; 64 - rem is in 1..=31.
            extra += unsafe {
                count_m256_shifted(v0, ctrl0, qb0, 0) + count_m256_shifted(v1, ctrl1, qb1, 64 - rem)
            };
        }
    } else if rem > 0 {
        // SAFETY: len >= 128 so [len-32..len] is within bounds.
        let v1 = unsafe { _mm256_loadu_si256(p.add(len - 32).cast()) };
        let ctrl1 = _mm256_subs_epu8(v20, v1);
        let qb1 = _mm256_or_si256(_mm256_cmpeq_epi8(v1, vq), _mm256_cmpeq_epi8(v1, vs));
        let any = _mm256_or_si256(ctrl1, qb1);
        if _mm256_testz_si256(any, any) == 0 {
            // SAFETY: Caller guaranteed AVX2 and POPCNT; 32 - rem is in 0..=31.
            extra += unsafe { count_m256_shifted(v1, ctrl1, qb1, 32 - rem) };
        }
    }
    extra
}

#[cfg(test)]
fn has_json_escape(block: &[u8; 16]) -> bool {
    crate::json_string::escape_mask(block) != 0
}

/// Typed schema shared by memory results and bundle tables.
/// Typed output columns shared by memory results, the manifest and `schema.json`,
/// including measure ownership and grain metadata from validation.
pub(crate) fn output_schema(recipe: &Recipe) -> serde_json::Map<String, serde_json::Value> {
    match crate::validation::output_schema(recipe) {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    }
}

/// Per-run cancellation and resource tracking passed through the executor.
pub(crate) struct RunControl<'a> {
    cancel: &'a dyn Cancellation,
    pool: Arc<PeakRecordingPool>,
    limit: usize,
}
impl<'a> RunControl<'a> {
    pub(crate) fn new(cancel: &'a dyn Cancellation, policy: &Policy) -> Self {
        let tracked: Arc<dyn MemoryPool> = Arc::new(TrackConsumersPool::new(
            GreedyMemoryPool::new(policy.limits.engine_bytes),
            NonZeroUsize::new(5).unwrap(),
        ));
        Self {
            cancel,
            pool: Arc::new(PeakRecordingPool::new(tracked)),
            limit: policy.limits.engine_bytes,
        }
    }
    pub(crate) fn cancel(&self) -> &dyn Cancellation {
        self.cancel
    }
    pub(crate) fn entered(&self, phase: crate::cancel::RunPhase) {
        self.cancel.entered(phase)
    }
    /// The run's engine pool: a hard reservation budget with no spill.
    pub(crate) fn memory_pool(&self) -> Arc<dyn MemoryPool> {
        self.pool.clone()
    }
    /// Record admission choices, budgets, tracked reservations and measured RSS.
    pub(crate) fn record(&self, report: &mut RunReport, recipe: &Recipe, policy: &Policy) {
        let manifest = &mut report.manifest;
        manifest["limits"] = json!(policy.limits);
        manifest["admission"] = admission(policy);
        manifest["engine_peak_reservation"] = json!({"peak_bytes":self.pool.peak_reserved(),
            "limit_bytes":self.limit,"spill":false,
            "scope":"tracked DataFusion pool reservations; some engine allocations are untracked"});
        manifest["peak_rss"] = peak_rss();
        let rss_measured = manifest["peak_rss"].get("bytes").is_some();
        if let Some(unknown) = manifest["unknown_measurements"].as_array_mut() {
            unknown
                .retain(|m| m != "engine_peak_reservation" && (m != "peak_rss" || !rss_measured));
        }
        if report.status != "failed" && report.status != "cancelled" {
            manifest["schema"] = serde_json::Value::Object(output_schema(recipe));
        }
    }
}
impl std::ops::Deref for RunControl<'_> {
    type Target = AtomicBool;
    fn deref(&self) -> &AtomicBool {
        self.cancel.flag()
    }
}

const RECONCILIATION_COUNTS: [&str; 4] = [
    "population_rows",
    "resolved_rows",
    "unresolved_rows",
    "null_rows",
];
const RECONCILIATION_TOTALS: [&str; 3] =
    ["population_total", "comparable_total", "unresolved_total"];

/// Typed columns of the bundle's reconciliation table. Totals are exact decimal or
/// integer text, because one table holds columns of different scales.
fn reconciliation_schema() -> serde_json::Value {
    let mut columns = vec![
        json!({"name":"scope","type":{"kind":"string"}}),
        json!({"name":"column","type":{"kind":"string"}}),
    ];
    columns.extend(
        RECONCILIATION_COUNTS
            .iter()
            .map(|n| json!({"name":n,"type":{"kind":"int64"}})),
    );
    columns.extend(
        RECONCILIATION_TOTALS
            .iter()
            .map(|n| json!({"name":n,"type":{"kind":"string"},"nullable":true})),
    );
    json!({"columns": columns})
}

enum ReconciliationScope<'a> {
    Output(&'a str),
    Combined,
}

#[cold]
#[inline(never)]
fn manifest_count_fallback(
    value: Option<&JsonValue>,
    path: impl FnOnce() -> String,
) -> Result<String> {
    if let Some(JsonValue::Number(number)) = value
        && let Some(parsed) = number.as_u64()
    {
        return Ok(parsed.to_string());
    }
    Err(Error::new(
        "INTERNAL_ERROR",
        "delivery",
        format!("manifest count {} must be an unsigned integer", path()),
    ))
}

#[inline]
fn is_canonical_u64(text: &str) -> bool {
    let bytes = text.as_bytes();
    match bytes.len() {
        1 => bytes[0].is_ascii_digit(),
        2..=19 => matches!(bytes[0], b'1'..=b'9') && bytes[1..].iter().all(u8::is_ascii_digit),
        20 => {
            bytes[0] == b'1'
                && bytes[1..].iter().all(u8::is_ascii_digit)
                && bytes <= b"18446744073709551615".as_slice()
        }
        _ => false,
    }
}

#[inline]
fn manifest_count_text<'a>(
    value: Option<&'a JsonValue>,
    path: impl FnOnce() -> String,
) -> Result<std::borrow::Cow<'a, str>> {
    if let Some(JsonValue::Number(number)) = value {
        let text = number.as_str();
        if is_canonical_u64(text) {
            return Ok(std::borrow::Cow::Borrowed(text));
        }
    }
    manifest_count_fallback(value, path).map(std::borrow::Cow::Owned)
}

#[inline]
fn manifest_count_value(value: Option<&JsonValue>, path: impl FnOnce() -> String) -> Result<Value> {
    if let Some(JsonValue::Number(number)) = value {
        let text = number.as_str();
        if is_canonical_u64(text) {
            return Ok(Value::Int64 {
                value: text.to_owned(),
            });
        }
    }
    manifest_count_fallback(value, path).map(|value| Value::Int64 { value })
}

#[cold]
#[inline(never)]
fn extract_scope_parts_slow<'a>(
    totals: &'a serde_json::Map<String, JsonValue>,
) -> (
    Option<&'a serde_json::Map<String, JsonValue>>,
    Option<&'a serde_json::Map<String, JsonValue>>,
) {
    let mut columns = None;
    let mut counts = None;
    for (key, value) in totals {
        match key.as_str() {
            "columns" => columns = value.as_object(),
            "rows" => counts = value.as_object(),
            _ => {}
        }
    }
    (columns, counts)
}

#[inline]
fn extract_scope_parts<'a>(
    totals: &'a serde_json::Map<String, JsonValue>,
) -> (
    Option<&'a serde_json::Map<String, JsonValue>>,
    Option<&'a serde_json::Map<String, JsonValue>>,
) {
    if totals.len() == 2 {
        let mut iter = totals.iter();
        if let (Some((k0, v0)), Some((k1, v1))) = (iter.next(), iter.next())
            && k0 == "columns"
            && k1 == "rows"
        {
            return (v0.as_object(), v1.as_object());
        }
    }
    extract_scope_parts_slow(totals)
}

#[cold]
#[inline(never)]
fn extract_counts_slow<'a>(
    map: &'a serde_json::Map<String, JsonValue>,
) -> (
    Option<&'a JsonValue>,
    Option<&'a JsonValue>,
    Option<&'a JsonValue>,
) {
    let mut population = None;
    let mut resolved = None;
    let mut unresolved = None;
    for (key, value) in map {
        match key.as_str() {
            "population" => population = Some(value),
            "resolved" => resolved = Some(value),
            "unresolved" => unresolved = Some(value),
            _ => {}
        }
    }
    (population, resolved, unresolved)
}

#[inline]
fn extract_counts<'a>(
    counts: Option<&'a serde_json::Map<String, JsonValue>>,
) -> (
    Option<&'a JsonValue>,
    Option<&'a JsonValue>,
    Option<&'a JsonValue>,
) {
    let Some(map) = counts else {
        return (None, None, None);
    };
    if map.len() == 3 {
        let mut iter = map.iter();
        if let (Some((k0, v0)), Some((k1, v1)), Some((k2, v2))) =
            (iter.next(), iter.next(), iter.next())
            && k0 == "population"
            && k1 == "resolved"
            && k2 == "unresolved"
        {
            return (Some(v0), Some(v1), Some(v2));
        }
    }
    extract_counts_slow(map)
}

#[cold]
#[inline(never)]
fn extract_sums_slow<'a>(
    map: &'a serde_json::Map<String, JsonValue>,
) -> (
    Option<&'a str>,
    Option<&'a JsonValue>,
    Option<&'a str>,
    Option<&'a str>,
) {
    let mut comparable = None;
    let mut null_rows = None;
    let mut population = None;
    let mut unresolved = None;
    for (key, value) in map {
        match key.as_str() {
            "comparable" => comparable = value.as_str(),
            "null_rows" => null_rows = Some(value),
            "population" => population = value.as_str(),
            "unresolved" => unresolved = value.as_str(),
            _ => {}
        }
    }
    (comparable, null_rows, population, unresolved)
}

#[inline]
fn extract_sums<'a>(
    sums: &'a JsonValue,
) -> (
    Option<&'a str>,
    Option<&'a JsonValue>,
    Option<&'a str>,
    Option<&'a str>,
) {
    let Some(map) = sums.as_object() else {
        return (None, None, None, None);
    };
    if map.len() == 4 {
        let mut iter = map.iter();
        if let (Some((k0, v0)), Some((k1, v1)), Some((k2, v2)), Some((k3, v3))) =
            (iter.next(), iter.next(), iter.next(), iter.next())
            && k0 == "comparable"
            && k1 == "null_rows"
            && k2 == "population"
            && k3 == "unresolved"
        {
            return (v0.as_str(), Some(v1), v2.as_str(), v3.as_str());
        }
    }
    extract_sums_slow(map)
}

fn reconciliation_row_template() -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("column".into(), Value::Null),
        ("comparable_total".into(), Value::Null),
        ("null_rows".into(), Value::Null),
        ("population_rows".into(), Value::Null),
        ("population_total".into(), Value::Null),
        ("resolved_rows".into(), Value::Null),
        ("scope".into(), Value::Null),
        ("unresolved_rows".into(), Value::Null),
        ("unresolved_total".into(), Value::Null),
    ])
}

fn append_reconciliation_rows(
    rows: &mut crate::engine::Table,
    template: &mut Option<BTreeMap<String, Value>>,
    scope: ReconciliationScope<'_>,
    totals: &serde_json::Map<String, JsonValue>,
) -> Result<()> {
    let (Some(columns), counts) = extract_scope_parts(totals) else {
        return Ok(());
    };
    let scope_name = match scope {
        ReconciliationScope::Output(name) => name,
        ReconciliationScope::Combined => "combined",
    };
    let scope_path = || match scope {
        ReconciliationScope::Output(name) => format!("totals.by_output[{}]", json!(name)),
        ReconciliationScope::Combined => "totals.combined".into(),
    };
    let (population_val, resolved_val, unresolved_val) = extract_counts(counts);
    let population_rows = manifest_count_text(population_val, || {
        format!("{}.rows.population", scope_path())
    })?;
    let resolved_rows =
        manifest_count_text(resolved_val, || format!("{}.rows.resolved", scope_path()))?;
    let unresolved_rows = manifest_count_text(unresolved_val, || {
        format!("{}.rows.unresolved", scope_path())
    })?;
    if columns.is_empty() {
        return Ok(());
    }

    let pop_str = population_rows.as_ref();
    let res_str = resolved_rows.as_ref();
    let unres_str = unresolved_rows.as_ref();
    let row_template = template.get_or_insert_with(reconciliation_row_template);
    rows.reserve(columns.len());
    for (column, sums) in columns {
        let (comparable, null_rows_val, population, unresolved) = extract_sums(sums);
        let null_rows = manifest_count_value(null_rows_val, || {
            format!("{}.columns[{}].null_rows", scope_path(), json!(column))
        })?;
        // Clone a fixed-key Value::Null template so BTreeMap skips sorting and
        // deduplicating keys and Value::clone sees only Null in the template.
        let mut row = row_template.clone();
        let mut values = row.values_mut();
        if let Some(slot) = values.next() {
            *slot = Value::String {
                value: column.clone(),
            };
        }
        if let Some(slot) = values.next()
            && let Some(text) = comparable
        {
            *slot = Value::String {
                value: text.to_owned(),
            };
        }
        if let Some(slot) = values.next() {
            *slot = null_rows;
        }
        if let Some(slot) = values.next() {
            *slot = Value::Int64 {
                value: pop_str.to_owned(),
            };
        }
        if let Some(slot) = values.next()
            && let Some(text) = population
        {
            *slot = Value::String {
                value: text.to_owned(),
            };
        }
        if let Some(slot) = values.next() {
            *slot = Value::Int64 {
                value: res_str.to_owned(),
            };
        }
        if let Some(slot) = values.next() {
            *slot = Value::String {
                value: scope_name.to_owned(),
            };
        }
        if let Some(slot) = values.next() {
            *slot = Value::Int64 {
                value: unres_str.to_owned(),
            };
        }
        if let Some(text) = unresolved
            && let Some(slot) = values.next()
        {
            *slot = Value::String {
                value: text.to_owned(),
            };
        }
        rows.push(row);
    }
    Ok(())
}

/// One row per scope (an output, or `combined`) and numeric output column:
/// the manifest's full-population, comparable and unresolved totals as a table.
/// A null total means some line's value was null, so no complete total exists.
fn reconciliation(manifest: &JsonValue) -> Result<crate::engine::Table> {
    let Some(totals) = manifest.get("totals").and_then(JsonValue::as_object) else {
        return Ok(vec![]);
    };
    let mut outputs = None;
    let mut combined = None;
    for (key, value) in totals {
        match key.as_str() {
            "by_output" => outputs = value.as_object(),
            "combined" => combined = value.as_object(),
            _ => {}
        }
    }
    let combined_cols = combined
        .and_then(|c| c.get("columns"))
        .and_then(JsonValue::as_object)
        .map_or(0, serde_json::Map::len);
    let estimated_rows = match outputs {
        Some(outputs) if outputs.len() <= 256 => {
            outputs
                .values()
                .filter_map(|t| {
                    t.as_object()?
                        .get("columns")?
                        .as_object()
                        .map(serde_json::Map::len)
                })
                .sum::<usize>()
                + combined_cols
        }
        Some(outputs) => outputs.len() + combined_cols,
        None => combined_cols,
    };
    let mut rows = Vec::with_capacity(estimated_rows);
    let mut template = None;
    if let Some(outputs) = outputs {
        for (scope, scope_totals) in outputs {
            if let Some(scope_totals) = scope_totals.as_object() {
                append_reconciliation_rows(
                    &mut rows,
                    &mut template,
                    ReconciliationScope::Output(scope),
                    scope_totals,
                )?;
            }
        }
    }
    if let Some(combined) = combined {
        append_reconciliation_rows(
            &mut rows,
            &mut template,
            ReconciliationScope::Combined,
            combined,
        )?;
    }
    Ok(rows)
}

/// Record on a failed bundle run that nothing was published, and what cleanup did.
pub(crate) fn undelivered(report: &mut RunReport, cleanup: crate::sink::DeliveryCleanup) {
    report.manifest["complete"] = json!(false);
    report.manifest["delivery"] = json!({"kind":"directory_bundle","encoding":"csv",
        "schema":"schema.json","status":report.status,"committed":false});
    report.manifest["cleanup"] = json!(cleanup);
}

/// Commit a successful run's staged bundle: the reconciliation table, the schema
/// and the complete-marker manifest. On failure the report records the delivery
/// outcome and cleanup evidence.
pub(crate) fn deliver(
    report: &mut RunReport,
    recipe: &Recipe,
    bundled: crate::results::Bundled<'_>,
    destination: &std::path::Path,
    control: &RunControl<'_>,
) {
    let delivering = std::time::Instant::now();
    let mut staged = bundled.staged;
    let mut schema = output_schema(recipe);
    for kind in crate::results::Record::ALL {
        // Allocation evidence exists only for recipes that allocate.
        if staged.has(kind.table()) {
            schema.insert(kind.table().into(), crate::results::record_schema());
        }
    }
    schema.insert("_reconciliation".into(), reconciliation_schema());
    let schema = serde_json::Value::Object(schema);
    let reconciled = (|| -> Result<()> {
        let table = "_reconciliation";
        staged.begin(table, crate::sink::schema_columns(&schema, table)?)?;
        for row in reconciliation(&report.manifest)? {
            staged.row(table, &row)?;
        }
        Ok(())
    })();
    // A bundle cannot record its own size: bytes_written is added to the run
    // report only after commit, so it is neither present nor "unknown" inside.
    if let Some(manifest) = report.manifest.as_object_mut() {
        manifest.remove("bytes_written");
    }
    if let Some(unknown) = report.manifest["unknown_measurements"].as_array_mut() {
        unknown.retain(|m| m != "bytes_written");
    }
    report.manifest["delivery"] = json!({"kind":"directory_bundle","encoding":"csv",
        "schema":"schema.json","status":"committed","committed":true});
    let published = match reconciled {
        Ok(()) => staged.commit(&schema, &report.manifest),
        Err(error) => Err(staged.fail(error)),
    };
    match published {
        Ok(published) => {
            // Like bytes_written, publication time is known only after commit,
            // so it is a separate key of the run report, absent from the bundle.
            report.manifest["delivery_us"] = json!(crate::adapters::micros(delivering));
            report.manifest["bytes_written"] = json!(published.bytes);
            report.manifest["bundle"] = json!(destination);
            report.manifest["cleanup"] = json!(published.cleanup);
            if control.load(std::sync::atomic::Ordering::Acquire) {
                report.manifest["post_commit"] = json!({"cancel_requested":true,
                    "effect":"none; the bundle was already committed"});
            }
        }
        Err(failure) => {
            report.status = if failure.error.code == "CANCELLED" {
                "cancelled"
            } else {
                "failed"
            }
            .into();
            undelivered(report, failure.cleanup);
            report.diagnostics.insert(0, failure.error);
        }
    }
}

/// Issue #67: an evidence record's batch size is its compact JSON length,
/// measured by `evidence_size` without building the text.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn samples() -> Vec<serde_json::Value> {
        let mut values = vec![
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(-1),
            json!(u64::MAX),
            json!(i64::MIN),
            json!(1.5),
            json!(-0.0),
            json!(1e300),
            json!(2.2250738585072014e-308),
            json!(0.1),
            json!(""),
            json!("plain"),
            json!("quote \" backslash \\ slash /"),
            json!("controls \u{0} \u{1} \u{8} \u{9} \u{a} \u{c} \u{d} \u{1f} \u{7f}"),
            json!("unicode é 漢字 🦀 \u{2028} \u{2029}"),
            json!([]),
            json!({}),
            json!([1, "a", [null, {}], {"k": []}]),
            json!({"": "", "a\"b": {"c\n": [1.25, -7, "x"]}}),
        ];
        values.push(json!({
            "original": {"amount": "0.00", "id": "00000"},
            "output": "lines_out",
            "reason": {"kind": "null"},
            "relationships": [],
            "source": {
                "binding": "binding:3470f8e8e7d4934d14553586cea450fe",
                "fingerprint": "94288a6353f170de718789f81be660cc9be6a3cd5f6cb1e8e9a010ca3164cdc5",
                "location": "/lines/0",
                "source": "lines"
            },
            "status": "matched"
        }));
        let long: String = (0..5000u32)
            .map(|i| {
                char::from_u32(if i % 7 == 0 { i % 32 } else { 32 + i % 90000 }).unwrap_or('?')
            })
            .collect();
        values.push(json!({ "long": long }));
        values
    }

    #[test]
    fn evidence_size_is_the_compact_json_length() {
        for value in samples() {
            let expected = serde_json::to_string(&value).unwrap().len();
            assert_eq!(evidence_size(&value).unwrap(), expected, "{value}");
        }
    }

    /// Time sizing evidence-shaped records (ignored; timing only).
    #[test]
    #[ignore]
    fn council_bench_evidence_size() {
        let records: Vec<serde_json::Value> = (0..200_000)
            .map(|i| {
                json!({
                    "original": {"amount": format!("{}.{:02}", i, i % 100), "id": format!("{i:05}"), "note": if i % 5 == 0 { "tab\there \"q\"" } else { "plain text value" }},
                    "output": "lines_out",
                    "reason": if i % 3 == 0 { json!({"kind": "null"}) } else { json!({"kind": "unmatched", "count": i, "share": 0.25 * f64::from(i % 9)}) },
                    "relationships": [{"id": "rel", "matched": i % 2 == 0, "keys": [format!("k{i}"), "x"]}],
                    "source": {
                        "binding": "binding:3470f8e8e7d4934d14553586cea450fe",
                        "fingerprint": "94288a6353f170de718789f81be660cc9be6a3cd5f6cb1e8e9a010ca3164cdc5",
                        "location": format!("/lines/{i}"),
                        "source": "lines"
                    },
                    "status": "matched"
                })
            })
            .collect();
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = records.iter().map(|r| evidence_size(r).unwrap()).sum();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH evidence_size_200k {best:.3} ms");
    }

    /// Every ASCII byte, alone and inside a run long enough to vectorize.
    #[test]
    fn evidence_size_escapes_every_ascii_byte() {
        for byte in 0..=0x7fu8 {
            let alone = char::from(byte).to_string();
            let run = format!("{}{alone}{}", "a".repeat(40), "é".repeat(20));
            for value in [json!(alone), json!({ run.clone(): [run] })] {
                let expected = serde_json::to_string(&value).unwrap().len();
                assert_eq!(evidence_size(&value).unwrap(), expected, "{byte:#x}");
            }
        }
    }

    #[test]
    fn evidence_size_matches_serde_json_at_each_byte_position() {
        const TEXT_LEN: usize = 47;
        for byte in 0..=u8::MAX {
            for position in 0..16 {
                let mut block = [b'a'; 16];
                block[position] = byte;
                assert_eq!(
                    has_json_escape(&block),
                    byte < 0x20 || byte == b'"' || byte == b'\\',
                    "byte {byte:#x} at block position {position}",
                );
            }

            // Embed each byte in a valid UTF-8 sequence where possible.
            let (encoded, width, offset) = match byte {
                0x00..=0x7f => ([byte, 0, 0, 0], 1, 0),
                0x80..=0xbf => ([0xc2, byte, 0, 0], 2, 1),
                0xc2..=0xdf => ([byte, 0x80, 0, 0], 2, 0),
                0xe0 => ([byte, 0xa0, 0x80, 0], 3, 0),
                0xe1..=0xef => ([byte, 0x80, 0x80, 0], 3, 0),
                0xf0 => ([byte, 0x90, 0x80, 0x80], 4, 0),
                0xf1..=0xf4 => ([byte, 0x80, 0x80, 0x80], 4, 0),
                _ => continue,
            };
            for start in 0..=TEXT_LEN - width {
                let mut bytes = [b'a'; TEXT_LEN];
                bytes[start..start + width].copy_from_slice(&encoded[..width]);
                let text = std::str::from_utf8(&bytes).unwrap();
                for value in [json!(text), json!({ text: null })] {
                    let expected = serde_json::to_string(&value).unwrap().len();
                    assert_eq!(
                        evidence_size(&value).unwrap(),
                        expected,
                        "byte {byte:#x} at position {} in {value}",
                        start + offset,
                    );
                }
            }
        }
    }

    #[test]
    fn evidence_size_preserves_arbitrary_precision_numbers() {
        let value: serde_json::Value = serde_json::from_str(
            "[-0.000,1E05432,12.34e-56789,343412345678910111213141516171819202122232425262728293034]",
        )
        .unwrap();
        assert_eq!(
            evidence_size(&value).unwrap(),
            serde_json::to_string(&value).unwrap().len(),
        );
    }

    /// A record whose serialization fails is a named error without its data,
    /// never a size of 0 that would slip past the batch byte limit.
    #[test]
    fn unmeasurable_record_is_an_error() {
        struct Refuses;
        impl serde::Serialize for Refuses {
            fn serialize<S: serde::Serializer>(
                &self,
                _: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                Err(<S::Error as serde::ser::Error>::custom("secret-value"))
            }
        }
        let error = measured(serialized_size(&Refuses)).unwrap_err();
        assert_eq!(
            (error.code.as_str(), error.phase.as_str()),
            ("INTERNAL_ERROR", "python")
        );
        assert!(!error.message.contains("secret-value"));
    }

    fn time_sizes(
        name: &str,
        records: &[serde_json::Value],
        size: &dyn Fn(&serde_json::Value) -> usize,
    ) {
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            total = records.iter().map(size).sum();
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH {name} {best:.3} ms");
    }

    #[test]
    #[ignore]
    fn council_bench_evidence_size_extra() {
        let numbers: Vec<serde_json::Value> = (0..200_000u64)
            .map(|i| {
                let values: Vec<serde_json::Value> = (0..40u64)
                    .map(|j| {
                        if j % 2 == 0 {
                            json!((i * 40 + j) as f64 * 1.2345e-7)
                        } else {
                            json!(-((i * j) as i64))
                        }
                    })
                    .collect();
                json!({"id": i, "values": values, "s": "short"})
            })
            .collect();
        time_sizes("number_heavy_200k", &numbers, &|r| {
            evidence_size(r).unwrap()
        });
        let text: String = (0..2048).map(|i| (b'a' + (i % 26) as u8) as char).collect();
        let quote: String = (0..500).map(|i| (b'A' + (i % 26) as u8) as char).collect();
        let escapes: Vec<serde_json::Value> = (0..200_000usize)
            .map(|i| {
                let mut k = text.clone();
                k.replace_range((i * 7) % 2048..(i * 7) % 2048 + 1, "\n");
                let mut q = quote.clone();
                q.replace_range((i * 13) % 500..(i * 13) % 500 + 1, "\"");
                json!({"k": k, "q": q})
            })
            .collect();
        time_sizes("long_one_escape_200k", &escapes, &|r| {
            evidence_size(r).unwrap()
        });
        let rows: Vec<serde_json::Value> = (0..400_000usize)
            .map(|i| json!({"id": format!("{i:06}"), "amount": format!("{}.{:02}", i, i % 100), "supplier": "ACME", "qty": "3"}))
            .collect();
        time_sizes("adapter_serialized_size_400k", &rows, &|r| {
            serialized_size(r).unwrap()
        });
    }

    /// Issue #69: a manifest with two scopes and two numeric columns each.
    fn reconciliation_manifest() -> serde_json::Value {
        let scope = json!({
            "rows": {"population": 3, "resolved": 2, "unresolved": 1},
            "columns": {
                "count": {"population": "-21", "comparable": "-14", "unresolved": "-7", "null_rows": 0},
                "expected": {"population": null, "comparable": "4.50", "unresolved": null, "null_rows": 1}
            }
        });
        json!({"totals": {"by_output": {"review": scope.clone()}, "combined": scope}})
    }

    #[test]
    fn reconciliation_copies_manifest_counts() {
        let rows = reconciliation(&reconciliation_manifest()).unwrap();
        assert_eq!(rows.len(), 4);
        let count = |row: &BTreeMap<String, Value>, key: &str| match &row[key] {
            Value::Int64 { value } => value.clone(),
            other => panic!("{key}: {other:?}"),
        };
        for row in &rows {
            assert_eq!(count(row, "population_rows"), "3");
            assert_eq!(count(row, "resolved_rows"), "2");
            assert_eq!(count(row, "unresolved_rows"), "1");
        }
        let expected = rows
            .iter()
            .find(|r| {
                r["column"]
                    == Value::String {
                        value: "expected".into(),
                    }
            })
            .unwrap();
        assert_eq!(count(expected, "null_rows"), "1");
        assert_eq!(expected["population_total"], Value::Null);
    }

    #[test]
    fn missing_or_malformed_manifest_count_is_a_named_error() {
        let fields: [(&[&str], &str); 4] = [
            (&["totals", "combined", "rows", "population"], "population"),
            (
                &["totals", "by_output", "review", "rows", "resolved"],
                "resolved",
            ),
            (&["totals", "combined", "rows", "unresolved"], "unresolved"),
            (
                &[
                    "totals",
                    "by_output",
                    "review",
                    "columns",
                    "count",
                    "null_rows",
                ],
                "null_rows",
            ),
        ];
        let corruptions = [
            None,
            Some(json!(null)),
            Some(json!("2")),
            Some(json!(-1)),
            Some(json!(1.5)),
        ];
        for (path, field) in fields {
            for corruption in &corruptions {
                let mut manifest = reconciliation_manifest();
                let (last, parents) = path.split_last().unwrap();
                let mut parent = &mut manifest;
                for key in parents {
                    parent = &mut parent[*key];
                }
                let parent = parent.as_object_mut().unwrap();
                match corruption {
                    None => {
                        parent.remove(*last);
                    }
                    Some(value) => {
                        parent.insert(last.to_string(), value.clone());
                    }
                }
                let error = reconciliation(&manifest).expect_err(&format!(
                    "{path:?} = {corruption:?} must not become a count"
                ));
                assert!(!error.code.is_empty());
                assert!(
                    error.message.contains(field),
                    "{path:?} = {corruption:?}: {}",
                    error.message
                );
            }
        }
    }

    /// Valid manifests keep producing exactly these rows, in this order.
    #[test]
    fn reconciliation_rows_follow_manifest_order() {
        let rows = reconciliation(&reconciliation_manifest()).unwrap();
        let text = |value: &str| Value::String {
            value: value.into(),
        };
        let int = |value: &str| Value::Int64 {
            value: value.into(),
        };
        let row = |scope: &str, column: &str, null_rows: &str, totals: [Value; 3]| {
            let [population, comparable, unresolved] = totals;
            BTreeMap::from([
                ("scope".to_string(), text(scope)),
                ("column".into(), text(column)),
                ("population_rows".into(), int("3")),
                ("resolved_rows".into(), int("2")),
                ("unresolved_rows".into(), int("1")),
                ("null_rows".into(), int(null_rows)),
                ("population_total".into(), population),
                ("comparable_total".into(), comparable),
                ("unresolved_total".into(), unresolved),
            ])
        };
        let count = || [text("-21"), text("-14"), text("-7")];
        let expected = || [Value::Null, text("4.50"), Value::Null];
        assert_eq!(
            rows,
            vec![
                row("review", "count", "0", count()),
                row("review", "expected", "1", expected()),
                row("combined", "count", "0", count()),
                row("combined", "expected", "1", expected()),
            ]
        );
    }

    #[test]
    fn reconciliation_count_path_quotes_names_as_json() {
        let column = "amount\"\n\\\u{1f}";
        let scope = json!({
            "rows": {"population": 3, "resolved": 2, "unresolved": 1},
            "columns": {(column): {"null_rows": "private count"}}
        });
        for (totals, path) in [
            (
                json!({"by_output": {"combined": scope}}),
                r#"totals.by_output["combined"].columns["amount\"\n\\\u001f"].null_rows"#,
            ),
            (
                json!({"combined": scope}),
                r#"totals.combined.columns["amount\"\n\\\u001f"].null_rows"#,
            ),
            (
                json!({"by_output": {"review\u{8}": scope}}),
                r#"totals.by_output["review\b"].columns["amount\"\n\\\u001f"].null_rows"#,
            ),
        ] {
            let error = reconciliation(&json!({"totals": totals})).unwrap_err();
            assert_eq!(error.code, "INTERNAL_ERROR");
            assert_eq!(error.phase, "delivery");
            assert_eq!(
                error.message,
                format!("manifest count {path} must be an unsigned integer")
            );
        }
    }

    #[test]
    fn reconciliation_count_error_aborts_bundle_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("bundle");
        let policy: Policy = serde_json::from_value(json!({
            "allowed_read_roots": [], "allowed_output_roots": [dir.path()]
        }))
        .unwrap();
        let recipe: Recipe = serde_json::from_value(json!({
            "format_version": "0.1", "name": "delivery test", "sources": [], "outputs": []
        }))
        .unwrap();
        let cancel = AtomicBool::new(false);
        let control = RunControl::new(&cancel, &policy);
        let staged = crate::sink::Staged::open(&destination, &policy, control.cancel()).unwrap();
        let bundled = crate::results::Bundled::new(staged, json!({}));
        let mut report = RunReport {
            run_id: "reconciliation-test".into(),
            status: "succeeded".into(),
            tables: BTreeMap::new(),
            evidence: vec![],
            candidate_evidence: vec![],
            detail_evidence: vec![],
            allocation_evidence: vec![],
            diagnostics: vec![],
            manifest: reconciliation_manifest(),
        };
        report.manifest["totals"]["by_output"]["review"]["columns"]["count"]["null_rows"] =
            json!("private");

        deliver(&mut report, &recipe, bundled, &destination, &control);

        assert_eq!(report.status, "failed");
        assert_eq!(report.manifest["delivery"]["committed"], false);
        assert_eq!(report.manifest["complete"], false);
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
        let error = &report.diagnostics[0];
        assert_eq!(error.code, "INTERNAL_ERROR");
        assert_eq!(error.phase, "delivery");
        assert_eq!(
            error.message,
            r#"manifest count totals.by_output["review"].columns["count"].null_rows must be an unsigned integer"#
        );
    }

    /// Run: cargo test --release --lib council_bench_reconciliation -- --ignored --nocapture
    #[test]
    #[ignore]
    fn council_bench_reconciliation() {
        let columns: serde_json::Map<String, serde_json::Value> = (0..40)
            .map(|c| {
                (
                    format!("amount_{c:02}"),
                    json!({"population": format!("{c}12345.67"), "comparable": "100.5", "unresolved": null, "null_rows": c}),
                )
            })
            .collect();
        let scope = json!({"rows": {"population": 1_000_000, "resolved": 999_000, "unresolved": 1_000}, "columns": columns});
        let by_output: serde_json::Map<String, serde_json::Value> = (0..50)
            .map(|o| (format!("output_{o:02}"), scope.clone()))
            .collect();
        let manifest = json!({"totals": {"by_output": by_output, "combined": scope}});
        let mut best = f64::INFINITY;
        let mut total = 0usize;
        for _ in 0..5 {
            let started = std::time::Instant::now();
            for _ in 0..100 {
                total += reconciliation(&manifest).unwrap().len();
            }
            best = best.min(started.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(total > 0);
        println!("COUNCIL_BENCH reconciliation_51x40_x100 {best:.3} ms");
    }

    #[test]
    #[ignore]
    fn council_bench_reconciliation_extra() {
        let shape = |scopes: usize, columns: usize| {
            let cols: serde_json::Map<String, serde_json::Value> = (0..columns)
                .map(|c| (format!("amount_{c:05}"), json!({"population": "1.5", "comparable": "1", "unresolved": null, "null_rows": c})))
                .collect();
            let scope = json!({"rows": {"population": 10, "resolved": 9, "unresolved": 1}, "columns": cols});
            let by_output: serde_json::Map<String, serde_json::Value> = (0..scopes)
                .map(|o| (format!("output_{o:05}"), scope.clone()))
                .collect();
            json!({"totals": {"by_output": by_output, "combined": scope}})
        };
        for (name, manifest) in [
            ("one_scope_10k_columns_x20", shape(0, 10_000)),
            ("5k_scopes_one_column_x20", shape(5_000, 1)),
        ] {
            let mut best = f64::INFINITY;
            let mut total = 0usize;
            for _ in 0..5 {
                let t = std::time::Instant::now();
                for _ in 0..20 {
                    total += reconciliation(&manifest).unwrap().len();
                }
                best = best.min(t.elapsed().as_secs_f64() * 1000.0);
            }
            assert!(total > 0);
            println!("COUNCIL_BENCH {name} {best:.3} ms");
        }
    }

    /// Verify every sizing backend (AVX2, SSE2, portable, u128) across every
    /// length boundary (0..=260), single-escape position, dense/control batching
    /// (> 50 AVX2 chunks = > 1600 bytes), and multi-byte UTF-8/CJK text.
    #[test]
    fn evidence_size_backends_match_serde_json_across_boundaries() {
        let check_all = |value: &serde_json::Value, label: &str| {
            let expected = serde_json::to_string(value).unwrap().len();
            assert_eq!(evidence_size(value).unwrap(), expected, "dispatch {label}");
            assert_eq!(
                usize::try_from(json_size_u128(value)).unwrap(),
                expected,
                "u128 {label}"
            );
            let (pb, pe) = json_size_portable(value);
            assert_eq!(pb + pe, expected, "portable {label}");
            #[cfg(target_arch = "x86_64")]
            {
                let (sb, se) = json_size_sse2(value);
                assert_eq!(sb + se, expected, "sse2 {label}");
                if std::arch::is_x86_feature_detected!("avx2")
                    && std::arch::is_x86_feature_detected!("popcnt")
                {
                    // SAFETY: AVX2 and POPCNT were just checked.
                    let (ab, ae) = unsafe { json_size_avx2(value) };
                    assert_eq!(ab + ae, expected, "avx2 {label}");
                }
            }
        };

        for value in samples() {
            check_all(&value, "sample");
        }

        // Every length 0..=260 with plain ASCII, all-quote, all-control, and escapes at edges.
        let special_bytes = [b'"', b'\\', b'\n', b'\t', b'\x00', b'\x0b', b'\x1f'];
        for len in 0..=260usize {
            let plain = "a".repeat(len);
            check_all(&json!(plain), &format!("plain len={len}"));
            check_all(
                &json!({ plain.clone(): plain }),
                &format!("plain_obj len={len}"),
            );

            let dense: String = (0..len)
                .map(|i| char::from(special_bytes[i % special_bytes.len()]))
                .collect();
            check_all(&json!(dense), &format!("dense len={len}"));

            let controls: String = (0..len).map(|i| char::from((i % 32) as u8)).collect();
            check_all(&json!(controls), &format!("controls len={len}"));

            if len > 0 {
                for &esc in &special_bytes {
                    for pos in [0, len / 2, len - 1] {
                        let mut bytes = vec![b'x'; len];
                        bytes[pos] = esc;
                        let s = std::str::from_utf8(&bytes).unwrap();
                        check_all(&json!(s), &format!("one esc={esc:#x} len={len} pos={pos}"));
                    }
                }
            }
        }

        // Long strings crossing the 50-chunk (1600-byte) branchless AVX2 batch limit.
        for len in [1600, 1631, 1632, 1633, 3500] {
            let controls: String = (0..len).map(|i| char::from((i % 32) as u8)).collect();
            check_all(&json!({"ctrl": controls}), &format!("long_ctrl len={len}"));
            let zeros = "\0".repeat(len);
            check_all(&json!({"zeros": zeros}), &format!("long_zeros len={len}"));
            let cjk: String = "日本語漢字中文".chars().cycle().take(len / 3 + 1).collect();
            check_all(&json!({"cjk": cjk}), &format!("long_cjk len={len}"));
        }
    }

    #[test]
    fn reconciliation_handles_u64_boundaries_and_nonstandard_objects() {
        let u64_max_manifest: JsonValue = serde_json::from_str(
            r#"{
                "totals": {
                    "extra": true,
                    "by_output": {
                        "skipped_missing_columns": {"rows": {"population": "ignored"}},
                        "empty_columns": {
                            "extra": 1,
                            "rows": {"population": 0, "resolved": 9, "unresolved": 10, "extra": 2},
                            "columns": {}
                        },
                        "boundaries": {
                            "extra": 1,
                            "rows": {
                                "population": 9999999999999999999,
                                "resolved": 10000000000000000000,
                                "unresolved": 18446744073709551615,
                                "extra": 2
                            },
                            "columns": {
                                "wide": {
                                    "null_rows": 18446744073709551615,
                                    "population": "100.00",
                                    "comparable": 42,
                                    "unresolved": "-5.25",
                                    "extra": "ignored"
                                },
                                "sparse": {
                                    "null_rows": 0
                                }
                            }
                        }
                    },
                    "combined": {
                        "rows": {"population": 1, "resolved": 1, "unresolved": 0},
                        "columns": {
                            "only": {"null_rows": 0, "population": "1", "comparable": "1", "unresolved": "0"}
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let rows = reconciliation(&u64_max_manifest).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0]["scope"],
            Value::String {
                value: "boundaries".into()
            }
        );
        assert_eq!(
            rows[0]["column"],
            Value::String {
                value: "sparse".into()
            }
        );
        assert_eq!(
            rows[0]["population_rows"],
            Value::Int64 {
                value: "9999999999999999999".into()
            }
        );
        assert_eq!(
            rows[0]["resolved_rows"],
            Value::Int64 {
                value: "10000000000000000000".into()
            }
        );
        assert_eq!(
            rows[0]["unresolved_rows"],
            Value::Int64 {
                value: "18446744073709551615".into()
            }
        );
        assert_eq!(rows[0]["null_rows"], Value::Int64 { value: "0".into() });
        assert_eq!(rows[0]["population_total"], Value::Null);
        assert_eq!(rows[0]["comparable_total"], Value::Null);
        assert_eq!(rows[0]["unresolved_total"], Value::Null);

        assert_eq!(
            rows[1]["column"],
            Value::String {
                value: "wide".into()
            }
        );
        assert_eq!(
            rows[1]["null_rows"],
            Value::Int64 {
                value: "18446744073709551615".into()
            }
        );
        assert_eq!(
            rows[1]["population_total"],
            Value::String {
                value: "100.00".into()
            }
        );
        assert_eq!(rows[1]["comparable_total"], Value::Null);
        assert_eq!(
            rows[1]["unresolved_total"],
            Value::String {
                value: "-5.25".into()
            }
        );

        assert_eq!(
            rows[2]["scope"],
            Value::String {
                value: "combined".into()
            }
        );
        assert_eq!(
            rows[2]["unresolved_total"],
            Value::String { value: "0".into() }
        );

        // u64::MAX + 1 must fail with INTERNAL_ERROR and must not leak the bad value.
        let overflow: JsonValue = serde_json::from_str(
            r#"{
                "totals": {
                    "combined": {
                        "rows": {"population": 18446744073709551616, "resolved": 0, "unresolved": 0},
                        "columns": {"c": {"null_rows": 0}}
                    }
                }
            }"#,
        )
        .unwrap();
        let err = reconciliation(&overflow).unwrap_err();
        assert_eq!(err.code, "INTERNAL_ERROR");
        assert_eq!(err.phase, "delivery");
        assert_eq!(
            err.message,
            "manifest count totals.combined.rows.population must be an unsigned integer"
        );

        // Empty columns object still validates row counts.
        let bad_empty_cols = json!({
            "totals": {
                "combined": {
                    "rows": {"population": "bad", "resolved": 0, "unresolved": 0},
                    "columns": {}
                }
            }
        });
        let err = reconciliation(&bad_empty_cols).unwrap_err();
        assert_eq!(
            err.message,
            "manifest count totals.combined.rows.population must be an unsigned integer"
        );

        // Non-object column summary fails on null_rows.
        let bad_sums = json!({
            "totals": {
                "combined": {
                    "rows": {"population": 1, "resolved": 1, "unresolved": 0},
                    "columns": {"c": null}
                }
            }
        });
        let err = reconciliation(&bad_sums).unwrap_err();
        assert_eq!(
            err.message,
            r#"manifest count totals.combined.columns["c"].null_rows must be an unsigned integer"#
        );
    }
}
