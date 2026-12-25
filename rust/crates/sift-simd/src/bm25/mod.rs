//! BM25 scoring, text folding, UTF-8 counting, doc-length expansion, BMW128, TID search, and LIKE kernels.
//!
//! All floating-point kernels strictly avoid FMA (`-ffp-contract=off` parity) so
//! scalar, AVX2, AVX-512, and NEON paths produce bit-identical IEEE-754 results.

use crate::popcount_u64;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::{
    ascii_fold_lower_neon, ascii_fold_upper_neon, bm25_score_batch_neon, bmw128_ub_neon,
    expand_dl_neon, sum_u8_neon, utf8_len_neon,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{
    ascii_fold_lower_avx2, ascii_fold_lower_avx512, ascii_fold_upper_avx2, ascii_fold_upper_avx512,
    bm25_knorm_batch_avx2, bm25_knorm_batch_avx512, bm25_score_batch_avx2, bm25_score_batch_avx512,
    bmw128_ub_avx2, expand_dl_avx2, like_find_byte_avx2, like_find_byte_avx512,
    like_match_prefix_avx2, sum_u8_avx2, tids_below_avx2, tids_below_avx512, utf8_len_avx2,
    utf8_len_avx512,
};

/// 128-doc Block-Max WAND header mirroring `SiftBmw128` in `src/bm25/posting/int.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bmw128 {
    pub max_tf: u8,
    pub flags: u8,
    pub min_dl: u16,
}

#[inline(always)]
pub(super) const fn ascii_lower_byte(b: u8) -> u8 {
    if b.is_ascii_uppercase() { b | 0x20 } else { b }
}

// ---------------------------------------------------------------------------
// Scalar reference kernels
// ---------------------------------------------------------------------------

/// Folds ASCII `'A'..='Z'` to `'a'..='z'` into `dst`; returns `true` iff any byte `>= 0x80` was seen.
pub fn ascii_fold_lower_scalar(src: &[u8], dst: &mut [u8]) -> bool {
    let n = src.len().min(dst.len());
    let mut hi = false;
    for i in 0..n {
        let b = src[i];
        hi |= (b & 0x80) != 0;
        dst[i] = ascii_lower_byte(b);
    }
    hi
}

/// Folds ASCII `'a'..='z'` to `'A'..='Z'` into `dst`.
pub fn ascii_fold_upper_scalar(src: &[u8], dst: &mut [u8]) {
    let n = src.len().min(dst.len());
    for i in 0..n {
        let b = src[i];
        dst[i] = if b.is_ascii_lowercase() { b - 32 } else { b };
    }
}

/// Counts the continuation bytes `10xxxxxx`.
#[inline(always)]
fn utf8_continuations(bytes: &[u8]) -> u32 {
    bytes.iter().map(|&b| u32::from((b & 0xC0) == 0x80)).sum()
}

/// Counts UTF-8 codepoints (`len - count((b & 0xC0) == 0x80)`).
pub fn utf8_len_scalar(bytes: &[u8]) -> u32 {
    let len = bytes.len();
    let mut cont = 0u32;
    let mut i = 0usize;
    while i + 8 <= len {
        let w = u64::from_le_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        if (w & 0x8080_8080_8080_8080) != 0 {
            cont += popcount_u64(w & !(w << 1) & 0x8080_8080_8080_8080);
        }
        i += 8;
    }
    (len as u32) - cont - utf8_continuations(&bytes[i..])
}

pub fn sum_u8_scalar(p: &[u8]) -> u32 {
    let mut s = 0u32;
    for &b in p {
        s = s.wrapping_add(u32::from(b));
    }
    s
}

/// Expands `n` quantized document lengths (`bits == 8` or `bits == 4`) into `dst[..n]`.
pub fn expand_dl_scalar(dst: &mut [u16], src: &[u8], n: usize, bits: u8) {
    let n = n.min(dst.len());
    if bits == 8 {
        for i in 0..n {
            dst[i] = u16::from(src[i]);
        }
    } else {
        for i in 0..n {
            dst[i] = u16::from((src[i >> 1] >> ((i & 1) * 4)) & 0x0F);
        }
    }
}

/// Upper-bound reduction over 128-doc BMW headers (strictly non-FMA IEEE `f32`).
pub fn bmw128_ub_scalar(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    let mut best = 0.0f32;
    for item in arr {
        let tf = f32::from(item.max_tf);
        let denom = (tf + k1_1mb) + (k1_b_inv * f32::from(item.min_dl));
        let s = if denom > 0.0 {
            (w_scale * tf) / denom
        } else {
            w_scale
        };
        if s > best {
            best = s;
        }
    }
    best
}

/// Counts entries in `tids` strictly less than `lim`.
pub fn tids_below_scalar(tids: &[u64], lim: u64) -> u32 {
    let mut c = 0u32;
    for &t in tids {
        c += u32::from(t < lim);
    }
    c
}

/// Exponential (galloping) search on ascending `tids[lo..]`: returns the first
/// index `>= lo` where `tids[idx] >= lim`, or `tids.len()` if all are below `lim`.
pub fn gallop_tid_scalar(tids: &[u64], mut lo: usize, lim: u64) -> usize {
    let n = tids.len();
    if lo >= n {
        return n;
    }
    let mut hi = lo;
    let mut step = 1usize;
    while hi < n && tids[hi] < lim {
        lo = hi + 1;
        hi = hi.saturating_add(step).min(n);
        step = step.saturating_mul(2);
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if tids[mid] < lim {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Exact non-FMA BM25 length-normalization kernel: `knorm[i] = c0 + c1 * (dl[i] as f32)`.
pub fn bm25_knorm_batch_scalar(knorm: &mut [f32], dl: &[u16], c0: f32, c1: f32) {
    let n = knorm.len().min(dl.len());
    for i in 0..n {
        knorm[i] = c0 + (c1 * f32::from(dl[i]));
    }
}

/// Exact non-FMA BM25 batch scoring kernel:
/// `scores[i] += w * (tf_f / (tf_f + knorm[i]))`.
pub fn bm25_score_batch_scalar(scores: &mut [f32], tf: &[u8], knorm: &[f32], w: f32) {
    let n = scores.len().min(tf.len()).min(knorm.len());
    for i in 0..n {
        let tf_f = f32::from(tf[i]);
        let x = tf_f / (tf_f + knorm[i]);
        scores[i] += w * x;
    }
}

pub fn like_find_byte_scalar(haystack: &[u8], needle: u8, fold_ascii: bool) -> Option<usize> {
    if !fold_ascii {
        return haystack.iter().position(|&b| b == needle);
    }
    let target = ascii_lower_byte(needle);
    if target.is_ascii_lowercase() {
        haystack.iter().position(|&b| (b | 0x20) == target)
    } else {
        haystack.iter().position(|&b| b == needle)
    }
}

pub fn like_match_prefix_scalar(haystack: &[u8], prefix: &[u8], fold_ascii: bool) -> bool {
    if haystack.len() < prefix.len() {
        return false;
    }
    if !fold_ascii {
        return &haystack[..prefix.len()] == prefix;
    }
    for i in 0..prefix.len() {
        if ascii_lower_byte(haystack[i]) != ascii_lower_byte(prefix[i]) {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Public dispatched wrappers
// ---------------------------------------------------------------------------

pub fn ascii_fold_lower(src: &[u8], dst: &mut [u8]) -> bool {
    dispatch!(
        ascii_fold_lower_scalar(src, dst),
        x86 use_avx512 => ascii_fold_lower_avx512,
        x86 use_avx2 => ascii_fold_lower_avx2,
        neon use_neon => ascii_fold_lower_neon
    )
}

pub fn ascii_fold_upper(src: &[u8], dst: &mut [u8]) {
    dispatch!(
        ascii_fold_upper_scalar(src, dst),
        x86 use_avx512 => ascii_fold_upper_avx512,
        x86 use_avx2 => ascii_fold_upper_avx2,
        neon use_neon => ascii_fold_upper_neon
    )
}

pub fn utf8_len(bytes: &[u8]) -> u32 {
    dispatch!(
        utf8_len_scalar(bytes),
        x86 use_avx512 => utf8_len_avx512,
        x86 use_avx2 => utf8_len_avx2,
        neon use_neon => utf8_len_neon
    )
}

pub fn sum_u8(p: &[u8]) -> u32 {
    dispatch!(sum_u8_scalar(p), x86 use_avx2 => sum_u8_avx2, neon use_neon => sum_u8_neon)
}

pub fn expand_dl(dst: &mut [u16], src: &[u8], n: usize, bits: u8) {
    dispatch!(
        expand_dl_scalar(dst, src, n, bits),
        x86 use_avx2 => expand_dl_avx2,
        neon use_neon => expand_dl_neon
    )
}

pub fn bmw128_ub(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    dispatch!(
        bmw128_ub_scalar(arr, k1_1mb, k1_b_inv, w_scale),
        x86 use_avx2 => bmw128_ub_avx2,
        neon use_neon => bmw128_ub_neon
    )
}

pub fn tids_below(tids: &[u64], lim: u64) -> u32 {
    dispatch!(
        tids_below_scalar(tids, lim),
        x86 use_avx512 => tids_below_avx512,
        x86 use_avx2 => tids_below_avx2
    )
}

pub fn gallop_tid(tids: &[u64], lo: usize, lim: u64) -> usize {
    gallop_tid_scalar(tids, lo, lim)
}

pub fn bm25_knorm_batch(knorm: &mut [f32], dl: &[u16], c0: f32, c1: f32) {
    dispatch!(
        bm25_knorm_batch_scalar(knorm, dl, c0, c1),
        x86 use_avx512 => bm25_knorm_batch_avx512,
        x86 use_avx2 => bm25_knorm_batch_avx2
    )
}

pub fn bm25_score_batch(scores: &mut [f32], tf: &[u8], knorm: &[f32], w: f32) {
    dispatch!(
        bm25_score_batch_scalar(scores, tf, knorm, w),
        x86 use_avx512 => bm25_score_batch_avx512,
        x86 use_avx2 => bm25_score_batch_avx2,
        neon use_neon => bm25_score_batch_neon
    )
}

pub fn like_find_byte(haystack: &[u8], needle: u8, fold_ascii: bool) -> Option<usize> {
    dispatch!(
        like_find_byte_scalar(haystack, needle, fold_ascii),
        x86 use_avx512 => like_find_byte_avx512,
        x86 use_avx2 => like_find_byte_avx2
    )
}

pub fn like_match_prefix(haystack: &[u8], prefix: &[u8], fold_ascii: bool) -> bool {
    dispatch!(
        like_match_prefix_scalar(haystack, prefix, fold_ascii),
        x86 use_avx2 => like_match_prefix_avx2
    )
}
