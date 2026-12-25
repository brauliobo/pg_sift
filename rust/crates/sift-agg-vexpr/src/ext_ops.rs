//! Safe vectorized expression helpers for `vexpr_ext`, `expr_coal_cache`, and `expr_str`.
//!
//! Moves bitmask algebra, fail-row pruning, name lookup, string comparison, ASCII LIKE/ILIKE
//! matching, `substr` bounds math, `ValCache` hash/freeze/disable policies, masked scatter,
//! timestamp unit extraction, and affine range checks into `#![forbid(unsafe_code)]` Rust.

use sift_shred::has_high_byte;
use sift_vec::VEC_WORDS;

use crate::val_cache::{VAL_CACHE_MAX_BYTES, VAL_CACHE_MAX_CAP, VAL_CACHE_MAX_ENTRIES};

/// Comparison operator codes matching `SiftCmpOp` (`src/agg/vexpr.h`).
pub const CMP_EQ: u32 = 0;
pub const CMP_NE: u32 = 1;
pub const CMP_LT: u32 = 2;
pub const CMP_LE: u32 = 3;
pub const CMP_GT: u32 = 4;

/// Number of 64-bit bitmap words needed to cover `n` rows.
#[inline]
pub const fn words_for_rows(n: u16) -> usize {
    (n as usize).div_ceil(64)
}

/// Bitmask for the final word of an `n`-row bitmap.
#[inline]
pub const fn tail_mask_u16(n: u16) -> u64 {
    let rem = n & 63;
    if rem == 0 { !0u64 } else { (1u64 << rem) - 1 }
}

/// All-ones mask for word `w` out of `nw` words with tail mask `tail`.
#[inline]
pub const fn word_ones(w: usize, nw: usize, tail: u64) -> u64 {
    if w + 1 == nw { tail } else { !0u64 }
}

/// Effective validity word `w` for a vector (`None` means `all_valid`).
#[inline]
pub fn valid_word(valid: Option<&[u64]>, w: usize, nw: usize, tail: u64) -> u64 {
    let ones = word_ones(w, nw, tail);
    match valid {
        None => ones,
        Some(vs) => vs.get(w).copied().unwrap_or(0) & ones,
    }
}

/// Bitmask of rows strictly before `fail_row` within word `w`.
#[inline]
pub const fn fail_live_word(fail_row: i32, w: usize) -> u64 {
    let lo = (w as i32) * 64;
    let hi = lo + 64;
    if fail_row >= hi {
        !0u64
    } else if fail_row <= lo {
        0
    } else {
        (1u64 << (fail_row - lo)) - 1
    }
}

/// Masks `m[..nw]` down to rows strictly before `fail_row` into `out[..nw]`.
pub fn mask_before_fail(out: &mut [u64], m: &[u64], fail_row: i32) {
    let nw = out.len().min(m.len()).min(VEC_WORDS);
    for w in 0..nw {
        out[w] = m[w] & fail_live_word(fail_row, w);
    }
}

/// Copies `src_valid` masked to `n` rows into `dst_valid`.
pub fn copy_valid_masked(dst_valid: &mut [u64], src_valid: &[u64], n: u16) {
    let nw = words_for_rows(n).min(dst_valid.len()).min(src_valid.len());
    let tail = tail_mask_u16(n);
    for w in 0..nw {
        dst_valid[w] = src_valid[w] & word_ones(w, nw, tail);
    }
}

/// Clears validity bits at or past `fail_row` into `buf`.
pub fn drop_dead_valid(src_valid: Option<&[u64]>, buf: &mut [u64], fail_row: i32, n: u16) {
    let nw = words_for_rows(n).min(buf.len());
    let tail = tail_mask_u16(n);
    for (w, dst) in buf.iter_mut().enumerate().take(nw) {
        *dst = valid_word(src_valid, w, nw, tail) & fail_live_word(fail_row, w);
    }
}

/// Combines validity masks for strict binary string concatenation.
pub fn concat_strict_valid(
    a_valid: Option<&[u64]>,
    b_valid: Option<&[u64]>,
    dst_valid: &mut [u64],
    n: u16,
) {
    let nw = words_for_rows(n).min(dst_valid.len());
    let tail = tail_mask_u16(n);
    for (w, dst) in dst_valid.iter_mut().enumerate().take(nw) {
        *dst = valid_word(a_valid, w, nw, tail) & valid_word(b_valid, w, nw, tail);
    }
}

/// Parses an ASCII `date_trunc` unit name into its `0..8` discriminant.
pub fn lookup_trunc_unit(s: &str) -> Option<i32> {
    const NAMES: [&str; 8] = [
        "second", "minute", "hour", "day", "week", "month", "quarter", "year",
    ];
    NAMES
        .iter()
        .position(|&name| s.eq_ignore_ascii_case(name))
        .map(|i| i as i32)
}

/// Parses an ASCII `EXTRACT(field FROM ...)` name into its `0..10` discriminant.
pub fn lookup_extract_field(s: &str) -> Option<i32> {
    const NAMES: [&str; 10] = [
        "year", "quarter", "month", "day", "dow", "isodow", "doy", "hour", "minute", "epoch",
    ];
    NAMES
        .iter()
        .position(|&name| s.eq_ignore_ascii_case(name))
        .map(|i| i as i32)
}

/// Compares two byte slices according to `SiftCmpOp` code `cmp`.
#[inline]
pub fn cmp_bytes_with_op(a: &[u8], b: &[u8], cmp: u32) -> bool {
    let ord = a.cmp(b);
    match cmp {
        CMP_EQ => ord.is_eq(),
        CMP_NE => ord.is_ne(),
        CMP_LT => ord.is_lt(),
        CMP_LE => ord.is_le(),
        CMP_GT => ord.is_gt(),
        _ => ord.is_ge(),
    }
}

/// Planned substring bounds before character/byte slicing.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SubstrPlan {
    /// Negative length passed to 3-arg `substr`: raises `E_SUBSTR`.
    NegLenError,
    /// Result is guaranteed empty.
    Empty,
    /// Valid 1-based start `s1` and (when `has_cnt`) positive character count `take`.
    Slice { s1: i64, take: i64 },
}

/// Computes PostgreSQL `substr(s, start [, count])` normalized bounds.
#[inline]
pub const fn plan_substr(s_pos: i64, l_len: i64, has_cnt: bool) -> SubstrPlan {
    if has_cnt && l_len < 0 {
        return SubstrPlan::NegLenError;
    }
    if has_cnt {
        let end = s_pos + l_len;
        if end < 1 {
            return SubstrPlan::Empty;
        }
        let s1 = if s_pos > 1 { s_pos } else { 1 };
        let tk = end - s1;
        if tk <= 0 {
            return SubstrPlan::Empty;
        }
        SubstrPlan::Slice { s1, take: tk }
    } else {
        let s1 = if s_pos > 1 { s_pos } else { 1 };
        SubstrPlan::Slice { s1, take: 0 }
    }
}

/// Computes `(byte_start, byte_len)` for an ASCII string given `SubstrPlan::Slice`.
#[inline]
pub const fn substr_ascii_slice(slen: u32, s1: i64, take: i64, has_cnt: bool) -> (usize, usize) {
    let bstart = if s1 > slen as i64 {
        slen
    } else {
        (s1 - 1) as u32
    };
    let rem = slen - bstart;
    let blen = if has_cnt {
        if take >= rem as i64 { rem } else { take as u32 }
    } else {
        rem
    };
    (bstart as usize, blen as usize)
}

/// Pure ASCII case-insensitive prefix/equal/suffix check for LIKE/ILIKE.
/// Returns `0` = no, `1` = yes, `-1` = need PG fallback.
///
/// Shapes from `col/like/simd.h`: `2=PREFIX`, `3=SUFFIX`, `4=EQUAL`.
pub fn like_ascii_ic(shape: u32, c_ctype: bool, has_ik: bool, needle: &[u8], s: &[u8]) -> i32 {
    if shape == 3 {
        if s.len() < needle.len() {
            return 0;
        }
        if !c_ctype && has_ik && has_high_byte(s) {
            return -1;
        }
        return i32::from(match_ascii_folded(&s[s.len() - needle.len()..], needle));
    }
    if shape == 4 || shape == 2 {
        if !c_ctype && has_ik && has_high_byte(s) {
            return -1;
        }
        let exact = shape == 4;
        if (exact && s.len() != needle.len()) || (!exact && s.len() < needle.len()) {
            return 0;
        }
        return i32::from(match_ascii_folded(&s[..needle.len()], needle));
    }
    -1
}

#[inline]
fn match_ascii_folded(part: &[u8], needle: &[u8]) -> bool {
    part.iter().zip(needle.iter()).all(|(&ch, &nb)| {
        let folded = if ch.is_ascii_uppercase() { ch + 32 } else { ch };
        folded == nb
    })
}

/// MurmurHash3 64-bit finalizer used by `SiftValCache` integer keys.
#[inline]
pub const fn murmurhash64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

/// Returns whether `SiftValCache` must freeze rather than accept another insertion.
#[inline]
pub const fn val_cache_must_freeze(
    n_entries: u32,
    mem_bytes: usize,
    cap: u32,
    slot_bytes: usize,
) -> bool {
    let need_grow = (n_entries + 1) * 2 > cap;
    (n_entries as usize) >= VAL_CACHE_MAX_ENTRIES
        || mem_bytes >= VAL_CACHE_MAX_BYTES
        || (need_grow
            && ((cap as usize) >= VAL_CACHE_MAX_CAP
                || mem_bytes + (cap as usize) * slot_bytes > VAL_CACHE_MAX_BYTES))
}

/// Returns whether a frozen `SiftValCache` should disable itself (hit rate < 10% after 4096 probes).
#[inline]
pub const fn val_cache_should_disable(probes: u32, hits: u32) -> bool {
    (probes as usize) >= VAL_CACHE_MAX_ENTRIES && (hits as u64) * 10 < (probes as u64)
}

/// Counts set bits across `mask[..]` (capped to `VEC_WORDS`).
#[inline]
pub fn mask_popcount(mask: &[u64]) -> u16 {
    let mut n = 0u32;
    for &w in mask.iter().take(VEC_WORDS) {
        n += w.count_ones();
    }
    n as u16
}

/// Scatters lanes selected by bitmask `take` starting at `base_r` from `src` to `dst`.
#[inline]
pub fn scatter_masked_slice<S: Copy, D>(
    src: &[S],
    dst: &mut [D],
    base_r: usize,
    mut take: u64,
    mut conv: impl FnMut(S) -> D,
) {
    while take != 0 {
        let r = base_r + take.trailing_zeros() as usize;
        take &= take - 1;
        if r < src.len() && r < dst.len() {
            dst[r] = conv(src[r]);
        }
    }
}

/// Extracts minute-of-hour (`unit_us == 60_000_000`) or hour-of-day from a PG timestamp.
#[inline]
pub const fn extract_time_unit(ts: i64, unit_us: i64) -> Option<i64> {
    if ts == i64::MIN || ts == i64::MAX || unit_us == 0 {
        return None;
    }
    let modulus = if unit_us == 60_000_000 { 60i64 } else { 24i64 };
    let q = ts / unit_us - if ts % unit_us < 0 { 1 } else { 0 };
    Some(((q % modulus) + modulus) % modulus)
}

/// Sets or clears row `r` in a `VEC_WORDS` validity bitmap.
#[inline]
pub fn set_valid_bit(valid: &mut [u64; VEC_WORDS], r: usize, is_valid: bool) {
    let w = r >> 6;
    let bit = 1u64 << (r & 63);
    if is_valid {
        valid[w] |= bit;
    } else {
        valid[w] &= !bit;
    }
}

/// Folds ASCII `'a'..='z'` to `'A'..='Z'` across `src` into `dst` (handles non-overlapping slices).
#[inline]
pub fn fold_ascii_upper_into(src: &[u8], dst: &mut [u8]) {
    for (d, &s) in dst.iter_mut().zip(src.iter()) {
        *d = if s.is_ascii_lowercase() { s - 32 } else { s };
    }
}

/// Folds ASCII `'a'..='z'` to `'A'..='Z'` in place.
#[inline]
pub fn fold_ascii_upper_in_place(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        if b.is_ascii_lowercase() {
            *b -= 32;
        }
    }
}

/// Prepares `out_valid` for `SVD_STRLEN` and zeroes invalid active rows in `oi`.
pub fn prepare_strlen_valid(
    bs_mask: &[u64; VEC_WORDS],
    src_valid: Option<&[u64]>,
    n_raw: usize,
    out_valid: &mut [u64; VEC_WORDS],
    oi: &mut [i64],
) {
    let nw = n_raw.div_ceil(64).min(VEC_WORDS);
    for w in 0..nw {
        let m = bs_mask[w];
        let v = match src_valid {
            None => m,
            Some(vs) => m & vs.get(w).copied().unwrap_or(0),
        };
        out_valid[w] = v;
        let mut inv = m & !v;
        while inv != 0 {
            let r = w * 64 + inv.trailing_zeros() as usize;
            if r < n_raw {
                oi[r] = 0;
            }
            inv &= inv - 1;
        }
    }
}

/// Evaluates `SVD_EXTRACT` over active rows of `bs_mask` using value reader `int_at`.
/// Returns `true` if every active row produced a valid non-null result.
pub fn eval_derive_extract(
    bs_mask: &[u64; VEC_WORDS],
    src_valid: Option<&[u64]>,
    n_raw: usize,
    unit_us: i64,
    int_at: impl Fn(usize) -> i64,
    oi: &mut [i64],
    out_valid: &mut [u64; VEC_WORDS],
) -> bool {
    let nw = n_raw.div_ceil(64).min(VEC_WORDS);
    let mut all_ok = true;
    for (w, &mask_word) in bs_mask.iter().enumerate().take(nw) {
        let mut bits = mask_word;
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if r >= n_raw {
                continue;
            }
            let is_src_valid = match src_valid {
                None => true,
                Some(vs) => ((vs.get(w).copied().unwrap_or(0) >> (r & 63)) & 1) != 0,
            };
            let ok_val = if is_src_valid {
                extract_time_unit(int_at(r), unit_us)
            } else {
                None
            };
            match ok_val {
                Some(x) => {
                    oi[r] = x;
                    set_valid_bit(out_valid, r, true);
                }
                None => {
                    oi[r] = 0;
                    set_valid_bit(out_valid, r, false);
                    all_ok = false;
                }
            }
        }
    }
    all_ok
}

/// Checks whether every valid active row in `bs_mask` lies in `[lo, hi]`.
pub fn check_affine_range(
    bs_mask: &[u64; VEC_WORDS],
    valid: Option<&[u64]>,
    n_raw: usize,
    lo: i64,
    hi: i64,
    int_at: impl Fn(usize) -> i64,
) -> bool {
    let nw = n_raw.div_ceil(64).min(VEC_WORDS);
    for (w, &mask_word) in bs_mask.iter().enumerate().take(nw) {
        let mut bits = mask_word;
        if let Some(vs) = valid {
            bits &= vs.get(w).copied().unwrap_or(0);
        }
        while bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            if r < n_raw {
                let x = int_at(r);
                if x < lo || x > hi {
                    return false;
                }
            }
        }
    }
    true
}
