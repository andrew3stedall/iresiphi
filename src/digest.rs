//! SHA-256 of what a run reads. Every input has a fingerprint, so hashing is a large part
//! of the time a run takes on a processor without instructions for it.
//!
//! One input goes to `ring`, whose assembly fits the processor. Several inputs at once are
//! hashed side by side in the eight lanes of an AVX2 register, which takes a quarter of
//! the time per byte.
use ring::digest::{SHA256, digest};

pub(crate) const BYTES: usize = 32;
/// How many inputs are hashed side by side.
pub(crate) const LANES: usize = 8;
/// With fewer inputs than this, hashing one after another is as fast.
const FEWEST_LANES: usize = 3;

/// The SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> [u8; BYTES] {
    let digest = digest(&SHA256, bytes);
    digest.as_ref().try_into().expect("a SHA-256 has 32 bytes")
}

/// The SHA-256 of `bytes` in hexadecimal.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    crate::validation::hex(&sha256(bytes))
}

/// The SHA-256 of each input.
pub(crate) fn sha256_each(inputs: &[&[u8]]) -> Vec<[u8; BYTES]> {
    #[cfg(target_arch = "x86_64")]
    if inputs.len() >= FEWEST_LANES && lanes::faster() {
        // SAFETY: `faster` found AVX2.
        return unsafe { lanes::sha256_each(inputs) };
    }
    inputs.iter().map(|bytes| sha256(bytes)).collect()
}

#[cfg(target_arch = "x86_64")]
mod lanes {
    use super::{BYTES, LANES};
    use std::arch::x86_64::*;

    const BLOCK: usize = 64;

    /// Whether eight lanes are faster than one input at a time: not on a processor that
    /// has instructions for SHA-256.
    pub(super) fn faster() -> bool {
        is_x86_feature_detected!("avx2") && !is_x86_feature_detected!("sha")
    }

    const INITIAL: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    /// One input on its way through a lane.
    struct Lane<'a> {
        /// Which input it is; none when every input is taken.
        input: Option<usize>,
        /// Whole blocks still to hash, then the padded end.
        blocks: &'a [u8],
        end: [u8; 2 * BLOCK],
        /// Bytes of `end` still to hash, from `end_at`.
        end_at: usize,
        end_len: usize,
    }

    impl<'a> Lane<'a> {
        fn idle() -> Self {
            Self {
                input: None,
                blocks: &[],
                end: [0; 2 * BLOCK],
                end_at: 0,
                end_len: 0,
            }
        }

        fn take(&mut self, input: usize, bytes: &'a [u8]) {
            let whole = bytes.len() / BLOCK * BLOCK;
            let (blocks, rest) = bytes.split_at(whole);
            self.input = Some(input);
            self.blocks = blocks;
            self.end = [0; 2 * BLOCK];
            self.end[..rest.len()].copy_from_slice(rest);
            self.end[rest.len()] = 0x80;
            // The length takes the last eight bytes of a block.
            self.end_len = if rest.len() + 9 <= BLOCK {
                BLOCK
            } else {
                2 * BLOCK
            };
            self.end_at = 0;
            let bits = (bytes.len() as u64) * 8;
            self.end[self.end_len - 8..self.end_len].copy_from_slice(&bits.to_be_bytes());
        }

        /// The next blocks of the input: how many follow each other in memory from where.
        fn next(&self) -> (usize, *const u8) {
            if !self.blocks.is_empty() {
                (self.blocks.len() / BLOCK, self.blocks.as_ptr())
            } else {
                let left = (self.end_len - self.end_at) / BLOCK;
                (left, self.end[self.end_at..].as_ptr())
            }
        }

        fn advance(&mut self, blocks: usize) {
            if !self.blocks.is_empty() {
                self.blocks = &self.blocks[blocks * BLOCK..];
            } else {
                self.end_at += blocks * BLOCK;
            }
        }
    }

    /// The SHA-256 of each input.
    #[target_feature(enable = "avx2")]
    pub(super) fn sha256_each(inputs: &[&[u8]]) -> Vec<[u8; BYTES]> {
        // Long inputs first, so that the lanes stay full to the end.
        let mut order: Vec<usize> = (0..inputs.len()).collect();
        order.sort_by_key(|&input| std::cmp::Reverse(inputs[input].len()));
        let mut order = order.into_iter();
        let mut found = vec![[0; BYTES]; inputs.len()];
        let mut lanes: [Lane<'_>; LANES] = std::array::from_fn(|_| Lane::idle());
        let mut state = [[0u32; LANES]; 8];
        let begin = |lane: usize, at: &mut Lane<'_>, state: &mut [[u32; LANES]; 8]| {
            for (word, first) in state.iter_mut().zip(INITIAL) {
                word[lane] = first;
            }
            debug_assert!(at.input.is_some());
        };
        for (lane, at) in lanes.iter_mut().enumerate() {
            if let Some(input) = order.next() {
                at.take(input, inputs[input]);
                begin(lane, at, &mut state);
            }
        }
        // A lane without an input reads this block again and again.
        let nothing = [0u8; BLOCK];
        loop {
            let mut blocks = usize::MAX;
            let mut from = [nothing.as_ptr(); LANES];
            let mut step = [0usize; LANES];
            for (lane, at) in lanes.iter().enumerate() {
                if at.input.is_some() {
                    let (count, start) = at.next();
                    blocks = blocks.min(count);
                    from[lane] = start;
                    step[lane] = BLOCK;
                }
            }
            if blocks == usize::MAX {
                return found;
            }
            // SAFETY: every lane with an input has at least `blocks` blocks from its
            // pointer on, and the others read `nothing` without moving.
            unsafe { compress(&mut state, from, step, blocks) };
            for (lane, at) in lanes.iter_mut().enumerate() {
                let Some(input) = at.input else { continue };
                at.advance(blocks);
                if at.next().0 > 0 {
                    continue;
                }
                for (bytes, word) in found[input].chunks_exact_mut(4).zip(&state) {
                    bytes.copy_from_slice(&word[lane].to_be_bytes());
                }
                match order.next() {
                    Some(input) => {
                        at.take(input, inputs[input]);
                        begin(lane, at, &mut state);
                    }
                    None => at.input = None,
                }
            }
        }
    }

    /// The constants of the rounds, each repeated for every lane.
    #[repr(align(32))]
    struct Rounds([[u32; LANES]; 64]);
    static ROUNDS: Rounds = {
        let mut rounds = [[0; LANES]; 64];
        let mut i = 0;
        while i < 64 {
            rounds[i] = [ROUND[i]; LANES];
            i += 1;
        }
        Rounds(rounds)
    };

    #[inline]
    #[target_feature(enable = "avx2")]
    fn rotate<const RIGHT: i32, const LEFT: i32>(x: __m256i) -> __m256i {
        _mm256_or_si256(_mm256_srli_epi32::<RIGHT>(x), _mm256_slli_epi32::<LEFT>(x))
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn xor3(a: __m256i, b: __m256i, c: __m256i) -> __m256i {
        _mm256_xor_si256(_mm256_xor_si256(a, b), c)
    }

    /// Eight words of each lane, from one 32-byte half of its block, as eight registers
    /// with one word of every lane.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn load(from: &[*const u8; LANES], at: usize) -> [__m256i; 8] {
        // SAFETY: the caller has 32 readable bytes at `at` in each lane.
        let pair = |low: usize, high: usize, offset: usize| unsafe {
            let first = _mm_loadu_si128(from[low].add(at + offset).cast());
            let second = _mm_loadu_si128(from[high].add(at + offset).cast());
            _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(first), second)
        };
        let swap = _mm256_setr_epi8(
            3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12, 3, 2, 1, 0, 7, 6, 5, 4, 11, 10,
            9, 8, 15, 14, 13, 12,
        );
        let four = |offset: usize| {
            let a = pair(0, 4, offset);
            let b = pair(1, 5, offset);
            let c = pair(2, 6, offset);
            let d = pair(3, 7, offset);
            let ab_low = _mm256_unpacklo_epi32(a, b);
            let ab_high = _mm256_unpackhi_epi32(a, b);
            let cd_low = _mm256_unpacklo_epi32(c, d);
            let cd_high = _mm256_unpackhi_epi32(c, d);
            [
                _mm256_shuffle_epi8(_mm256_unpacklo_epi64(ab_low, cd_low), swap),
                _mm256_shuffle_epi8(_mm256_unpackhi_epi64(ab_low, cd_low), swap),
                _mm256_shuffle_epi8(_mm256_unpacklo_epi64(ab_high, cd_high), swap),
                _mm256_shuffle_epi8(_mm256_unpackhi_epi64(ab_high, cd_high), swap),
            ]
        };
        let [w0, w1, w2, w3] = four(0);
        let [w4, w5, w6, w7] = four(16);
        [w0, w1, w2, w3, w4, w5, w6, w7]
    }

    /// Hash `count` blocks in every lane: block `n` of a lane is at `from + n * step`.
    #[target_feature(enable = "avx2")]
    unsafe fn compress(
        state: &mut [[u32; LANES]; 8],
        mut from: [*const u8; LANES],
        step: [usize; LANES],
        count: usize,
    ) {
        // SAFETY: a row of `state` is 32 bytes, and unaligned access is allowed.
        let read = |row: &[u32; LANES]| unsafe { _mm256_loadu_si256(row.as_ptr().cast()) };
        let mut held: [__m256i; 8] = std::array::from_fn(|i| read(&state[i]));
        for _ in 0..count {
            // SAFETY: the caller has a whole block at `from` in each lane.
            let (low, high) = unsafe { (load(&from, 0), load(&from, 32)) };
            let mut w = [
                low[0], low[1], low[2], low[3], low[4], low[5], low[6], low[7], high[0], high[1],
                high[2], high[3], high[4], high[5], high[6], high[7],
            ];
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = held;
            let mut b_xor_c = _mm256_xor_si256(b, c);
            macro_rules! round {
                ($a:ident $b:ident $c:ident $d:ident $e:ident $f:ident $g:ident $h:ident, $word:expr, $i:expr) => {
                    // SAFETY: the constants are aligned to 32 bytes.
                    let constant = unsafe { _mm256_load_si256(ROUNDS.0[$i].as_ptr().cast()) };
                    let s1 = xor3(
                        rotate::<6, 26>($e),
                        rotate::<11, 21>($e),
                        rotate::<25, 7>($e),
                    );
                    let choice =
                        _mm256_xor_si256(_mm256_and_si256(_mm256_xor_si256($f, $g), $e), $g);
                    let t = _mm256_add_epi32(
                        _mm256_add_epi32(_mm256_add_epi32($h, constant), $word),
                        _mm256_add_epi32(s1, choice),
                    );
                    $d = _mm256_add_epi32($d, t);
                    let s0 = xor3(
                        rotate::<2, 30>($a),
                        rotate::<13, 19>($a),
                        rotate::<22, 10>($a),
                    );
                    let a_xor_b = _mm256_xor_si256($a, $b);
                    let majority = _mm256_xor_si256(_mm256_and_si256(a_xor_b, b_xor_c), $b);
                    b_xor_c = a_xor_b;
                    $h = _mm256_add_epi32(_mm256_add_epi32(t, s0), majority);
                };
            }
            macro_rules! word {
                ($i:expr) => {{
                    let w15 = w[($i + 1) & 15];
                    let w2 = w[($i + 14) & 15];
                    let s0 = xor3(
                        rotate::<7, 25>(w15),
                        rotate::<18, 14>(w15),
                        _mm256_srli_epi32::<3>(w15),
                    );
                    let s1 = xor3(
                        rotate::<17, 15>(w2),
                        rotate::<19, 13>(w2),
                        _mm256_srli_epi32::<10>(w2),
                    );
                    let next = _mm256_add_epi32(
                        _mm256_add_epi32(w[$i & 15], s0),
                        _mm256_add_epi32(w[($i + 9) & 15], s1),
                    );
                    w[$i & 15] = next;
                    next
                }};
            }
            macro_rules! eight {
                ($i:expr, $word:ident) => {
                    round!(a b c d e f g h, $word!($i), $i);
                    round!(h a b c d e f g, $word!($i + 1), $i + 1);
                    round!(g h a b c d e f, $word!($i + 2), $i + 2);
                    round!(f g h a b c d e, $word!($i + 3), $i + 3);
                    round!(e f g h a b c d, $word!($i + 4), $i + 4);
                    round!(d e f g h a b c, $word!($i + 5), $i + 5);
                    round!(c d e f g h a b, $word!($i + 6), $i + 6);
                    round!(b c d e f g h a, $word!($i + 7), $i + 7);
                };
            }
            macro_rules! first {
                ($i:expr) => {
                    w[$i]
                };
            }
            eight!(0, first);
            eight!(8, first);
            eight!(16, word);
            eight!(24, word);
            eight!(32, word);
            eight!(40, word);
            eight!(48, word);
            eight!(56, word);
            // The last round leaves words that no later one reads.
            let _ = (b_xor_c, w);
            for (held, new) in held.iter_mut().zip([a, b, c, d, e, f, g, h]) {
                *held = _mm256_add_epi32(*held, new);
            }
            for (from, step) in from.iter_mut().zip(step) {
                // Past the last block this may point one past the end, and is not read.
                *from = from.wrapping_add(step);
            }
        }
        for (row, held) in state.iter_mut().zip(held) {
            // SAFETY: a row is 32 bytes, and unaligned access is allowed.
            unsafe { _mm256_storeu_si256(row.as_mut_ptr().cast(), held) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn expected(bytes: &[u8]) -> [u8; BYTES] {
        Sha256::digest(bytes).into()
    }

    fn bytes(len: usize, seed: usize) -> Vec<u8> {
        let next = |i: usize| (i.wrapping_mul(2_654_435_761) ^ seed.wrapping_mul(40_503)) >> 7;
        (0..len).map(|i| next(i) as u8).collect()
    }

    #[test]
    fn several_inputs_have_the_digest_each_has_alone() {
        // Every length of the last block, and inputs of very different sizes together.
        let sizes: Vec<usize> = (0..200).chain([1000, 4096, 65_537, 3, 0]).collect();
        let inputs: Vec<_> = sizes.iter().map(|&len| bytes(len, len + 7)).collect();
        for count in [0, 1, 2, 3, 7, 8, 9, 17, inputs.len()] {
            let some: Vec<&[u8]> = inputs[inputs.len() - count..]
                .iter()
                .map(Vec::as_slice)
                .collect();
            let all: Vec<_> = some.iter().map(|bytes| expected(bytes)).collect();
            assert_eq!(sha256_each(&some), all, "{count} inputs");
        }
        assert_eq!(sha256(&inputs[150]), expected(&inputs[150]));
    }
}
