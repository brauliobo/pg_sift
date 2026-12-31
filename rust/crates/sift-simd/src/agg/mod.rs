//! Vectorized aggregation predicates, reductions, hashing, CRC32C, and hash-table probing kernels.

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::blocks::map_chunks;
use crate::words::pack_word;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::{crc32c_update_neon, ht_match16_neon, ht_next_occupied_neon};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{
    agg_hash_core_sse42, cmp_f64_avx2, cmp_f64_avx512, cmp_i32_avx2, cmp_i32_avx512, cmp_i64_avx2, cmp_i64_avx512,
    crc32c_update_sse42, hash_i64_avx2, hash_i64_avx512, ht_match16_avx2, ht_next_occupied_avx2,
    ht_next_occupied_avx512, in_set_i64_avx2, in_set_i64_avx512, minmax_f64_avx2, minmax_i64_avx2, minmax_i64_avx512,
    sum_f64_avx2, sum_f64_avx512, sum_i64_avx2, sum_i64_avx512, wide_batch_hash_sse42,
};

/// Predicate comparison operator mirroring `SiftCmpOp` in `src/agg/vec.h`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CmpOp {
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
}

pub(super) const F8_NAN_BITS: u64 = 0x7FF8_0000_0000_0000;
const F8_FLIP: i64 = i64::MAX;

#[inline(always)]
fn canon_nan(x: f64) -> f64 {
    if x.is_nan() { f64::from_bits(F8_NAN_BITS) } else { x }
}

/// Three-way comparison in PostgreSQL `float8` total order:
/// `NaN == NaN > +Infinity`, `-0.0 == +0.0`.
#[inline(always)]
pub fn f8_cmp(a: f64, b: f64) -> i32 {
    let an = a.is_nan();
    let bn = b.is_nan();
    if an || bn { i32::from(an) - i32::from(bn) } else { i32::from(a > b) - i32::from(a < b) }
}

impl CmpOp {
    /// Whether the operator accepts a comparison that ended as `cmp`.
    #[inline(always)]
    pub const fn holds(self, cmp: i32) -> bool {
        match self {
            Self::Eq => cmp == 0,
            Self::Ne => cmp != 0,
            Self::Lt => cmp < 0,
            Self::Le => cmp <= 0,
            Self::Gt => cmp > 0,
            Self::Ge => cmp >= 0,
        }
    }
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn cmp_sel(op: CmpOp, lt: u64, eq: u64, full: u64) -> u64 {
    match op {
        CmpOp::Eq => eq,
        CmpOp::Ne => !eq & full,
        CmpOp::Lt => lt,
        CmpOp::Le => lt | eq,
        CmpOp::Gt => !(lt | eq) & full,
        CmpOp::Ge => !lt & full,
    }
}

#[inline(always)]
pub(super) fn row_selected(mask: Option<&[u64]>, i: usize) -> bool {
    match mask {
        None => true,
        Some(m) => ((m[i >> 6] >> (i & 63)) & 1) != 0,
    }
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn any_row_selected(mask: Option<&[u64]>, n: usize) -> bool {
    if n == 0 {
        return false;
    }
    let Some(m) = mask else {
        return true;
    };
    let nw = n.div_ceil(64).min(m.len());
    for (w, &word) in m[..nw].iter().enumerate() {
        let valid = if w + 1 == nw && (n & 63) != 0 { (1u64 << (n & 63)) - 1 } else { u64::MAX };
        if (word & valid) != 0 {
            return true;
        }
    }
    false
}

/// Float8 key for `minmax_f64` where `-0.0` maps to `+0.0` (`0`) and all NaNs map to `F8_NAN_BITS`.
#[inline(always)]
pub(super) fn ak_f8_key(x: f64) -> i64 {
    let b = if x.is_nan() {
        F8_NAN_BITS
    } else if x == 0.0 {
        0u64
    } else {
        x.to_bits()
    };
    (b as i64) ^ (((b as i64) >> 63) & F8_FLIP)
}

#[inline(always)]
fn ak_f8_of_key(k: i64) -> f64 {
    let b = (k ^ ((k >> 63) & F8_FLIP)) as u64;
    f64::from_bits(b)
}

/// Resolves `-0.0`/`+0.0` and NaN payload tie-breaking by keeping the last selected matching value.
#[inline(always)]
pub(super) fn f8_extrema_resolve(lo: i64, hi: i64, v: &[f64], mask: Option<&[u64]>) -> (f64, f64) {
    let mut mn = ak_f8_of_key(lo);
    let mut mx = ak_f8_of_key(hi);
    let mut find_lo = lo == 0 || lo == F8_NAN_BITS as i64;
    let mut find_hi = hi == 0 || hi == F8_NAN_BITS as i64;
    let mut i = v.len();
    while i > 0 && (find_lo || find_hi) {
        i -= 1;
        if row_selected(mask, i) {
            let k = ak_f8_key(v[i]);
            if find_lo && k == lo {
                mn = v[i];
                find_lo = false;
            }
            if find_hi && k == hi {
                mx = v[i];
                find_hi = false;
            }
        }
    }
    (mn, mx)
}

/// Fixed 8-lane reduction tree matching `ak_f64_tree` in `src/agg/kern/int.h`.
#[inline(always)]
pub(super) fn f64_tree_sum(a: [f64; 8], init: f64) -> f64 {
    canon_nan(init + (((a[0] + a[1]) + (a[2] + a[3])) + ((a[4] + a[5]) + (a[6] + a[7]))))
}

/// The values of `v`, whose first row is `from`, that `mask` selects.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn selected<'a, T: Copy>(v: &'a [T], mask: Option<&'a [u64]>, from: usize) -> impl Iterator<Item = T> + 'a {
    v.iter().enumerate().filter(move |&(i, _)| row_selected(mask, from + i)).map(|(_, &x)| x)
}

/// Adds the rows of `v`, whose first row is `from`, to their lanes of `a` and reduces the lanes.
#[inline(always)]
pub(super) fn f64_tail_sum(mut a: [f64; 8], v: &[f64], mask: Option<&[u64]>, from: usize, init: f64) -> f64 {
    for (i, &x) in (from..).zip(v) {
        a[i & 7] += if row_selected(mask, i) { x } else { 0.0 };
    }
    f64_tree_sum(a, init)
}

/// Single-value 64-bit mixer matching `sift_aggk_hash1` in `src/agg/vec.h`.
#[inline]
pub const fn hash1(mut x: u64) -> u64 {
    x = (x ^ (x >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 32)
}

/// Slice-by-8 Castagnoli CRC32C lookup tables (polynomial `0x82F6_3B78`).
const CRC32C_TABLES: [[u32; 256]; 8] = {
    let mut tabs = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i != 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k != 8 {
            c = if (c & 1) != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
            k += 1;
        }
        tabs[0][i] = c;
        i += 1;
    }
    let mut t = 1usize;
    while t != 8 {
        let mut j = 0usize;
        while j != 256 {
            let prev = tabs[t - 1][j];
            tabs[t][j] = (prev >> 8) ^ tabs[0][(prev & 0xFF) as usize];
            j += 1;
        }
        t += 1;
    }
    tabs
};

#[inline(always)]
fn crc32c_sw_u64(crc: u32, w: u64) -> u32 {
    let x = w ^ u64::from(crc);
    CRC32C_TABLES[7][(x & 0xFF) as usize]
        ^ CRC32C_TABLES[6][((x >> 8) & 0xFF) as usize]
        ^ CRC32C_TABLES[5][((x >> 16) & 0xFF) as usize]
        ^ CRC32C_TABLES[4][((x >> 24) & 0xFF) as usize]
        ^ CRC32C_TABLES[3][((x >> 32) & 0xFF) as usize]
        ^ CRC32C_TABLES[2][((x >> 40) & 0xFF) as usize]
        ^ CRC32C_TABLES[1][((x >> 48) & 0xFF) as usize]
        ^ CRC32C_TABLES[0][(x >> 56) as usize]
}

#[inline(always)]
fn crc32c_sw_u8(crc: u32, b: u8) -> u32 {
    (crc >> 8) ^ CRC32C_TABLES[0][((crc ^ u32::from(b)) & 0xFF) as usize]
}

/// Per-lane stride (bytes) for 3-way parallel hardware CRC32C folding.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) const CRC32C_STRIDE: usize = 256;

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
const fn gf2_matrix_times(mat: &[u32; 32], mut vec: u32) -> u32 {
    let mut sum = 0u32;
    let mut i = 0usize;
    while vec != 0 {
        if (vec & 1) != 0 {
            sum ^= mat[i];
        }
        vec >>= 1;
        i += 1;
    }
    sum
}

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
const fn gf2_matrix_square(mat: &[u32; 32]) -> [u32; 32] {
    let mut out = [0u32; 32];
    let mut n = 0usize;
    while n != 32 {
        out[n] = gf2_matrix_times(mat, mat[n]);
        n += 1;
    }
    out
}

/// Precomputed 4x256 byte lookup table shifting a CRC32C state by a fixed number of zero bytes.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
const fn shift_table(bytes: usize) -> [[u32; 256]; 4] {
    let mut odd = [0u32; 32];
    odd[0] = 0x82F6_3B78;
    let mut row = 1u32;
    let mut n = 1usize;
    while n != 32 {
        odd[n] = row;
        row <<= 1;
        n += 1;
    }
    let mut even = gf2_matrix_square(&odd);
    odd = gf2_matrix_square(&even);
    even = gf2_matrix_square(&odd); // 1 byte

    let mut mat = [0u32; 32];
    let mut k = 0usize;
    while k != 32 {
        mat[k] = 1u32 << k;
        k += 1;
    }
    let mut base = even;
    let mut rem = bytes;
    while rem != 0 {
        if (rem & 1) != 0 {
            let mut next = [0u32; 32];
            let mut j = 0usize;
            while j != 32 {
                next[j] = gf2_matrix_times(&base, mat[j]);
                j += 1;
            }
            mat = next;
        }
        base = gf2_matrix_square(&base);
        rem >>= 1;
    }

    let mut tab = [[0u32; 256]; 4];
    let mut g = 0usize;
    while g != 4 {
        let mut v = 0usize;
        while v != 256 {
            tab[g][v] = gf2_matrix_times(&mat, (v as u32) << (g * 8));
            v += 1;
        }
        g += 1;
    }
    tab
}

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
fn crc32c_shift<const BYTES: usize>(crc: u32) -> u32 {
    let table = &const { shift_table(BYTES) };
    table[0][(crc & 0xFF) as usize]
        ^ table[1][((crc >> 8) & 0xFF) as usize]
        ^ table[2][((crc >> 16) & 0xFF) as usize]
        ^ table[3][(crc >> 24) as usize]
}

/// Hashes `L` rows at a time with `block`, gathering them through `sel` when given, and the rest one by one.
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(super) fn hash_lanes<const L: usize>(
    h: &mut [u64],
    v: &[i64],
    sel: Option<&[u16]>,
    mix: bool,
    mut block: impl FnMut(&mut [u64; L], &[i64; L]),
) {
    match sel {
        None => map_chunks(v, h, |v, h| block(h, v), |v, h| hash_i64_scalar(h, v, None, mix)),
        Some(s) => map_chunks(
            s,
            h,
            |s: &[u16; L], h| block(h, &s.map(|row| v[usize::from(row)])),
            |s, h| hash_i64_scalar(h, v, Some(s), mix),
        ),
    }
}

/// Hardware CRC32C: three interleaved `CRC32C_STRIDE` lanes while they fit, then 8, 4, 2 and 1 bytes. `S` is the
/// register type of the 64-bit step.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
unsafe fn read_u64_le(p: *const u8, off: usize) -> u64 {
    // SAFETY: caller guarantees 8 readable bytes at `p + off`.
    u64::from_le(unsafe { p.add(off).cast::<u64>().read_unaligned() })
}

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
pub(super) fn crc32c_hw<S: Copy>(
    mut crc: u32,
    data: &[u8],
    widen: impl Fn(u32) -> S,
    narrow: impl Fn(S) -> u32,
    step64: impl Fn(S, u64) -> S,
    step32: impl Fn(u32, u32) -> u32,
    step16: impl Fn(u32, u16) -> u32,
    step8: impl Fn(u32, u8) -> u32,
) -> u32 {
    let mut p = data.as_ptr();
    let mut rem = data.len();
    if rem >= 8 {
        while rem >= 3 * CRC32C_STRIDE {
            let [mut c0, mut c1, mut c2] = [widen(crc), widen(0), widen(0)];
            for lane_off in (0..CRC32C_STRIDE).step_by(32) {
                // SAFETY: `CRC32C_STRIDE == 256` is a multiple of 32, so all three lanes stay in bounds.
                unsafe {
                    let p0 = p.add(lane_off);
                    let (p1, p2) = (p0.add(CRC32C_STRIDE), p0.add(2 * CRC32C_STRIDE));
                    for off in [0usize, 8, 16, 24] {
                        c0 = step64(c0, read_u64_le(p0, off));
                        c1 = step64(c1, read_u64_le(p1, off));
                        c2 = step64(c2, read_u64_le(p2, off));
                    }
                }
            }
            crc = crc32c_shift::<{ 2 * CRC32C_STRIDE }>(narrow(c0))
                ^ crc32c_shift::<CRC32C_STRIDE>(narrow(c1))
                ^ narrow(c2);
            // SAFETY: `rem >= 3 * CRC32C_STRIDE`.
            p = unsafe { p.add(3 * CRC32C_STRIDE) };
            rem -= 3 * CRC32C_STRIDE;
        }
        let mut c = widen(crc);
        while rem >= 32 {
            // SAFETY: `rem >= 32` guarantees 32 readable bytes at `p`.
            unsafe {
                for off in [0usize, 8, 16, 24] {
                    c = step64(c, read_u64_le(p, off));
                }
                p = p.add(32);
            }
            rem -= 32;
        }
        while rem >= 8 {
            // SAFETY: `rem >= 8` guarantees 8 readable bytes at `p`.
            unsafe {
                c = step64(c, read_u64_le(p, 0));
                p = p.add(8);
            }
            rem -= 8;
        }
        crc = narrow(c);
    }
    // SAFETY: `rem < 8` after the 8-byte loop above, and `p` covers `rem` readable bytes.
    unsafe { tail_lt8(crc, p, rem, step32, step16, step8) }
}

/// Processes a `< 8`-byte tail at `p` in little-endian 4/2/1-byte chunks.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
pub(crate) unsafe fn tail_lt8<A>(
    mut acc: A,
    p: *const u8,
    rem: usize,
    on_u32: impl FnOnce(A, u32) -> A,
    on_u16: impl FnOnce(A, u16) -> A,
    on_u8: impl FnOnce(A, u8) -> A,
) -> A {
    if rem == 0 || p.is_null() {
        return acc;
    }
    // SAFETY: caller guarantees `rem < 8`, `rem > 0`, and `p` is non-null with `rem` readable bytes.
    let mut s = unsafe { core::slice::from_raw_parts(p, rem) };
    if let Some((h, t)) = s.split_first_chunk::<4>() {
        acc = on_u32(acc, u32::from_le_bytes(*h));
        s = t;
    }
    if let Some((h, t)) = s.split_first_chunk::<2>() {
        acc = on_u16(acc, u16::from_le_bytes(*h));
        s = t;
    }
    if let Some(&b) = s.first() {
        acc = on_u8(acc, b);
    }
    acc
}

// ---------------------------------------------------------------------------
// Scalar reference kernels
// ---------------------------------------------------------------------------

#[inline(always)]
fn cmp_scalar<T: Copy>(out: &mut [u64], v: &[T], op: CmpOp, cmp: impl Fn(T) -> i32) {
    for (slot, chunk) in out.iter_mut().zip(v.chunks(64)) {
        *slot = chunk.iter().enumerate().fold(0u64, |w, (j, &x)| w | (u64::from(op.holds(cmp(x))) << j));
    }
}

pub fn cmp_i32_scalar(out: &mut [u64], v: &[i32], op: CmpOp, c: i32) {
    cmp_scalar(out, v, op, |x| i32::from(x > c) - i32::from(x < c));
}

pub fn cmp_i64_scalar(out: &mut [u64], v: &[i64], op: CmpOp, c: i64) {
    cmp_scalar(out, v, op, |x| i32::from(x > c) - i32::from(x < c));
}

pub fn cmp_f64_scalar(out: &mut [u64], v: &[f64], op: CmpOp, c: f64) {
    cmp_scalar(out, v, op, |x| f8_cmp(x, c));
}

pub fn in_set_i64_scalar(out: &mut [u64], v: &[i64], set: &[i64]) {
    for (slot, chunk) in out.iter_mut().zip(v.chunks(64)) {
        *slot = chunk.iter().enumerate().fold(0u64, |w, (j, x)| w | (u64::from(set.contains(x)) << j));
    }
}

pub fn sum_i64_scalar(v: &[i64], mask: Option<&[u64]>) -> i128 {
    let mut s = 0u128;
    for (i, &x) in v.iter().enumerate() {
        if row_selected(mask, i) {
            s = s.wrapping_add(i128::from(x) as u128);
        }
    }
    s as i128
}

pub fn sum_f64_scalar(v: &[f64], mask: Option<&[u64]>, init: f64) -> f64 {
    f64_tail_sum([0.0; 8], v, mask, 0, init)
}

fn minmax_ord<T: Copy + Ord>(v: &[T], mask: Option<&[u64]>) -> Option<(T, T)> {
    let rows = v.iter().enumerate().filter(|&(i, _)| row_selected(mask, i)).map(|(_, &x)| (x, x));
    rows.reduce(|(lo, hi), (x, _)| (lo.min(x), hi.max(x)))
}

pub fn minmax_i64_scalar(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    minmax_ord(v, mask)
}

pub fn minmax_i32(v: &[i32], mask: Option<&[u64]>) -> Option<(i32, i32)> {
    minmax_ord(v, mask)
}

pub fn sum_i32(v: &[i32], mask: Option<&[u64]>) -> i64 {
    v.iter().enumerate().filter(|&(i, _)| row_selected(mask, i)).map(|(_, &x)| i64::from(x)).sum()
}

#[inline(always)]
fn cmp_pairs<T: Copy>(out: &mut [u64], a: &[T], b: &[T], holds: impl Fn(T, T) -> bool) {
    for ((slot, a), b) in out.iter_mut().zip(a.chunks(64)).zip(b.chunks(64)) {
        *slot = pack_word(a.iter().zip(b).map(|(&x, &y)| holds(x, y)));
    }
}

/// Bit `i` of `out` tells whether `a[i] op b[i]`.
pub fn cmp_pairs_i64(out: &mut [u64], a: &[i64], b: &[i64], op: CmpOp) {
    cmp_pairs(out, a, b, |x, y| op.holds(x.cmp(&y) as i32));
}

/// [`cmp_pairs_i64`] in the order of PostgreSQL's `float8`.
pub fn cmp_pairs_f64(out: &mut [u64], a: &[f64], b: &[f64], op: CmpOp) {
    cmp_pairs(out, a, b, |x, y| op.holds(f8_cmp(x, y)));
}

pub fn minmax_f64_scalar(v: &[f64], mask: Option<&[u64]>) -> Option<(f64, f64)> {
    let mut any = false;
    let mut lo = 0i64;
    let mut hi = 0i64;
    for (i, &x) in v.iter().enumerate() {
        if row_selected(mask, i) {
            let k = ak_f8_key(x);
            if !any || k < lo {
                lo = k;
            }
            if !any || k > hi {
                hi = k;
            }
            any = true;
        }
    }
    if any { Some(f8_extrema_resolve(lo, hi, v, mask)) } else { None }
}

pub fn hash_i64_scalar(h: &mut [u64], v: &[i64], sel: Option<&[u16]>, mix: bool) {
    let n = match sel {
        Some(s) => h.len().min(s.len()),
        None => h.len().min(v.len()),
    };
    for i in 0..n {
        let row = match sel {
            Some(s) => usize::from(s[i]),
            None => i,
        };
        let x = v[row] as u64;
        let inp = if mix { h[i].rotate_left(5) ^ x } else { x };
        h[i] = hash1(inp);
    }
}

/// Incremental Castagnoli CRC32C update (scalar slice-by-8).
pub fn crc32c_update_scalar(mut crc: u32, data: &[u8]) -> u32 {
    let (chunks, tail) = data.as_chunks::<8>();
    for chunk in chunks {
        crc = crc32c_sw_u64(crc, u64::from_le_bytes(*chunk));
    }
    for &b in tail {
        crc = crc32c_sw_u8(crc, b);
    }
    crc
}

/// Standard finalized Castagnoli CRC32C (`crc32c_scalar(b"123456789") == 0xE306_9283`).
pub fn crc32c_scalar(data: &[u8]) -> u32 {
    !crc32c_update_scalar(!0u32, data)
}

pub fn ht_match16_scalar(ctrl: &[u8; 16], byte: u8) -> u32 {
    let mut m = 0u32;
    for (i, &c) in ctrl.iter().enumerate() {
        m |= u32::from(c == byte) << i;
    }
    m
}

pub fn ht_next_occupied_scalar(ctrl: &[u8], pos: usize) -> usize {
    let start = pos.min(ctrl.len());
    start + ctrl[start..].iter().position(|&c| (c & 0x80) != 0).unwrap_or(ctrl.len() - start)
}

// ---------------------------------------------------------------------------
// Public dispatched wrappers
// ---------------------------------------------------------------------------

pub fn cmp_i32(out: &mut [u64], v: &[i32], op: CmpOp, c: i32) {
    dispatch!(
        cmp_i32_scalar(out, v, op, c),
        x86 use_avx512 => cmp_i32_avx512,
        x86 use_avx2 => cmp_i32_avx2
    )
}

pub fn cmp_i64(out: &mut [u64], v: &[i64], op: CmpOp, c: i64) {
    dispatch!(
        cmp_i64_scalar(out, v, op, c),
        x86 use_avx512 => cmp_i64_avx512,
        x86 use_avx2 => cmp_i64_avx2
    )
}

pub fn cmp_f64(out: &mut [u64], v: &[f64], op: CmpOp, c: f64) {
    dispatch!(
        cmp_f64_scalar(out, v, op, c),
        x86 use_avx512 => cmp_f64_avx512,
        x86 use_avx2 => cmp_f64_avx2
    )
}

pub fn in_set_i64(out: &mut [u64], v: &[i64], set: &[i64]) {
    dispatch!(
        in_set_i64_scalar(out, v, set),
        x86 use_avx512 => in_set_i64_avx512,
        x86 use_avx2 => in_set_i64_avx2
    )
}

pub fn sum_i64(v: &[i64], mask: Option<&[u64]>) -> i128 {
    dispatch!(
        sum_i64_scalar(v, mask),
        x86 use_avx512 => sum_i64_avx512,
        x86 use_avx2 => sum_i64_avx2
    )
}

pub fn sum_i64_checked(v: &[i64], mask: Option<&[u64]>) -> Option<i64> {
    i64::try_from(sum_i64(v, mask)).ok()
}

pub fn sum_f64(v: &[f64], mask: Option<&[u64]>, init: f64) -> f64 {
    dispatch!(
        sum_f64_scalar(v, mask, init),
        x86 use_avx512 => sum_f64_avx512,
        x86 use_avx2 => sum_f64_avx2
    )
}

pub fn minmax_i64(v: &[i64], mask: Option<&[u64]>) -> Option<(i64, i64)> {
    dispatch!(
        minmax_i64_scalar(v, mask),
        x86 use_avx512 => minmax_i64_avx512,
        x86 use_avx2 => minmax_i64_avx2
    )
}

pub fn minmax_f64(v: &[f64], mask: Option<&[u64]>) -> Option<(f64, f64)> {
    dispatch!(minmax_f64_scalar(v, mask), x86 use_avx2 => minmax_f64_avx2)
}

pub fn hash_i64(h: &mut [u64], v: &[i64], sel: Option<&[u16]>, mix: bool) {
    dispatch!(
        hash_i64_scalar(h, v, sel, mix),
        x86 use_avx512 => hash_i64_avx512,
        x86 use_avx2 => hash_i64_avx2
    )
}

#[inline(always)]
fn key_lanes([mut c0, mut c1, mut c2]: [u32; 3], first: u64, rest: &[u8], step: impl Fn(u32, u64) -> u32) -> [u32; 3] {
    use sift_abi::bytes::{u64_at, word_at_le};
    c0 = step(c0, first);
    let (blocks, tail) = rest.as_chunks::<24>();
    for block in blocks {
        c1 = step(c1, u64_at(block, 0));
        c2 = step(c2, u64_at(block, 8));
        c0 = step(c0, u64_at(block, 16));
    }
    if !tail.is_empty() {
        c1 = step(c1, word_at_le(tail));
    }
    if tail.len() > 8 {
        c2 = step(c2, word_at_le(&tail[8..]));
    }
    if tail.len() > 16 {
        c0 = step(c0, word_at_le(&tail[16..]));
    }
    [c0, c1, c2]
}

fn key_lanes_scalar(seeds: [u32; 3], first: u64, rest: &[u8]) -> [u32; 3] {
    key_lanes(seeds, first, rest, crc32c_sw_u64)
}

/// Updates three interleaved key hash lanes, zero-padding the final partial word.
#[inline]
pub fn crc32c_key_lanes(seeds: [u32; 3], first: u64, rest: &[u8]) -> [u32; 3] {
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    use neon::key_lanes_neon;
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    use x86::key_lanes_sse42;
    dispatch!(key_lanes_scalar(seeds, first, rest),
        x86 use_sse42 => key_lanes_sse42,
        neon use_arm_crc32 => key_lanes_neon)
}

/// Incremental Castagnoli CRC32C update dispatched across SSE4.2, ARM CRC32, and software tables.
#[inline]
pub fn crc32c_update(crc: u32, data: &[u8]) -> u32 {
    dispatch!(
        crc32c_update_scalar(crc, data),
        x86 use_sse42 => crc32c_update_sse42,
        neon use_arm_crc32 => crc32c_update_neon
    )
}

/// Continues a finished checksum over `data`: `crc32c_extend(0, data) == crc32c(data)`.
#[inline]
pub fn crc32c_extend(crc: u32, data: &[u8]) -> u32 {
    !crc32c_update(!crc, data)
}

/// The checksum of `data` with the four bytes at `field`, where it is stored, taken as zero.
pub fn crc32c_without_field(data: &[u8], field: usize) -> u32 {
    let (head, tail) = (&data[..field], &data[field + 4..]);
    !crc32c_update(crc32c_update(crc32c_update(!0, head), &[0; 4]), tail)
}

/// Finalized Castagnoli CRC32C checksum (`crc32c(b"123456789") == 0xE306_9283`).
#[inline]
pub fn crc32c(data: &[u8]) -> u32 {
    !crc32c_update(!0u32, data)
}

#[inline(always)]
pub fn agg_hash_core_hw(w0: u64, r: &[u8], total: u32) -> Option<u64> {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if crate::cpu::cpu_state().use_sse42() {
        // SAFETY: `use_sse42()` verified SSE4.2 support.
        return Some(unsafe { agg_hash_core_sse42(w0, r, total) });
    }
    let _ = (w0, r, total);
    None
}

/// Hashes `n` wide keys in one SSE4.2 dispatch when supported; returns `false` on scalar fallback.
///
/// # Safety
/// `off`, `len`, `nulls`, `hash` must cover `n` elements with `(off[k], len[k])` in bounds of `buf`.
#[inline(always)]
pub unsafe fn wide_batch_hash_hw(
    buf: *const u8,
    off: *const u32,
    len: *const u32,
    nulls: *const u64,
    hash: *mut u64,
    n: usize,
) -> bool {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if crate::cpu::cpu_state().use_sse42() {
        // SAFETY: `use_sse42()` verified SSE4.2 support and caller guarantees buffer bounds.
        unsafe { wide_batch_hash_sse42(buf, off, len, nulls, hash, n) };
        return true;
    }
    let _ = (buf, off, len, nulls, hash, n);
    false
}

pub fn ht_match16(ctrl: &[u8; 16], byte: u8) -> u32 {
    dispatch!(
        ht_match16_scalar(ctrl, byte),
        x86 use_avx2 => ht_match16_avx2,
        neon use_neon => ht_match16_neon
    )
}

pub fn ht_next_occupied(ctrl: &[u8], pos: usize) -> usize {
    dispatch!(
        ht_next_occupied_scalar(ctrl, pos),
        x86 use_avx512 => ht_next_occupied_avx512,
        x86 use_avx2 => ht_next_occupied_avx2,
        neon use_neon => ht_next_occupied_neon
    )
}
