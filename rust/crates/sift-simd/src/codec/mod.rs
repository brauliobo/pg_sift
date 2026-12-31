//! Columnar chunk codec, range/LUT filter, zone-map, BSS, ALP, and ALP-RD SIMD kernels.

use crate::words::{pack_word, scalar_words};

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
macro_rules! for_i64_kernel {
    ($name:ident, $features:literal, $lanes:literal, $src:ty, $set1:expr, $add:ident, $store:ident, $widen:expr,
     $scalar:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub fn $name(src: &[$src], base: i64, dst: &mut [i64]) {
            let vb = $set1(base);
            let block = |s: &[$src; $lanes], d: &mut [i64; $lanes]| $store(d, $add($widen(s), vb));
            map_chunks(src, dst, block, |s, d| $scalar(s, base, d));
        }
    };
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod avx2_filter;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod hpack;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod pack_x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use avx2::{
    alp_f8_from_keys_avx2, alprd_decode_f8_avx2, bss_decode_f8_avx2, bss_encode_f8_avx2, delta_u32_avx2,
    for_i64_sel_u64_avx2, for_i64_u8_avx2, for_i64_u16_avx2, for_i64_u32_avx2, for_i64_u64_avx2, i64_stats_delta_avx2,
    max32_avx2, prefix32_avx2, prefix64_avx2, sub_base_u32_avx2,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use avx2_filter::{
    lut_u32_avx2, range_u8_avx2, range_u16_avx2, range_u32_avx2, range_u64_avx2, zone_notnull_avx2, zone_range_avx2,
    zone_set_avx2,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use avx512::{
    alp_f8_from_keys_avx512, for_i64_u8_avx512, for_i64_u16_avx512, for_i64_u32_avx512, for_i64_u64_avx512,
    max32_avx512, range_u8_avx512, range_u16_avx512, range_u32_avx512, range_u64_avx512, zone_notnull_avx512,
    zone_range_avx512,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use hpack::{hpack_bitmap_avx2, hpack_range_avx2, hpack_set_avx2};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::{alp_f8_from_keys_neon, for_i64_u32_neon, for_i64_u64_neon, max32_neon, range_u8_neon};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use pack_x86::{pack32_avx2, pack32_avx512, unpack32_avx2, unpack32_avx512};

/// Delta & run statistics returned by [`i64_stats_delta`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct I64StatsDelta {
    pub min: i64,
    pub max: i64,
    pub dmin: i64,
    pub dmax: i64,
    pub nruns: u32,
}

/// Number of `u32` words occupied by `rows` vertical 32-lane rows at bit width `width`.
#[inline]
pub const fn pack_stride(rows: u32, width: u32) -> usize {
    if rows == 32 { (32 * width) as usize } else { (32 * (rows * width).div_ceil(32)) as usize }
}

/// Total `u32` words needed to bit-pack `rows` vertical 32-lane rows at bit width `width`.
#[inline]
pub const fn packed_u32_len(rows: u32, width: u32) -> usize {
    let full = (rows / 32) as usize;
    let rem = rows % 32;
    let mut words = full * (32 * width as usize);
    if rem != 0 {
        words += pack_stride(rem, width);
    }
    words
}

/// Order-preserving `i64` key of an IEEE-754 `f64` (preserving `-0.0 < +0.0`, canonicalizing NaN).
#[inline]
pub fn f8_to_key(f: f64) -> i64 {
    let b = if f.is_nan() { 0x7FF8_0000_0000_0000u64 } else { f.to_bits() };
    (b ^ (((b as i64) >> 63) as u64 >> 1)) as i64
}

/// Inverse of [`f8_to_key`].
#[inline]
pub fn f8_from_key(k: i64) -> f64 {
    let b = (k as u64) ^ ((k >> 63) as u64 >> 1);
    f64::from_bits(b)
}

#[inline(always)]
fn bit_tail_mask(n: usize, w: usize) -> u64 {
    let rem = n.saturating_sub(w * 64);
    if rem >= 64 {
        u64::MAX
    } else if rem == 0 {
        0
    } else {
        (1u64 << rem) - 1
    }
}

#[inline(always)]
fn alprd_bits_scalar(p: &[u8], at: u64, w: u8) -> u64 {
    let byte = (at >> 3) as usize;
    let mut buf = [0u8; 8];
    let avail = p.len().saturating_sub(byte).min(8);
    buf[..avail].copy_from_slice(&p[byte..byte + avail]);
    let acc = u64::from_le_bytes(buf);
    let mask = if w >= 64 { u64::MAX } else { (1u64 << w) - 1 };
    (acc >> (at & 7)) & mask
}

#[inline(always)]
const fn width_mask(width: u32) -> u32 {
    if width >= 32 { u32::MAX } else { (1u32 << width) - 1 }
}

/// Visits every row of `rows` vertical 32-lane rows packed at `width` bits: the index of its first 32-word packed
/// group, the index of its 32-word unpacked row, its bit shift, and whether it continues into the next packed group.
#[inline(always)]
fn for_packed_rows(width: u32, rows: u32, mut row: impl FnMut(usize, usize, u32, bool)) {
    let mut rem = rows;
    let mut packed = 0usize;
    let mut unpacked = 0usize;
    while rem > 0 {
        let block = rem.min(32);
        for r in 0..block {
            let bit = r * width;
            let shift = bit & 31;
            row(packed + (bit >> 5) as usize, unpacked + r as usize, shift, shift + width > 32);
        }
        packed += pack_stride(block, width) / 32;
        unpacked += block as usize;
        rem -= block;
    }
}

/// Folds the values and deltas of `v[from..]` into `s`.
#[inline(always)]
fn stats_from(s: &mut I64StatsDelta, v: &[i64], from: usize) {
    for i in from..v.len() {
        let cur = v[i];
        let d = (cur as u64).wrapping_sub(v[i - 1] as u64) as i64;
        s.min = s.min.min(cur);
        s.max = s.max.max(cur);
        s.dmin = s.dmin.min(d);
        s.dmax = s.dmax.max(d);
        s.nruns += u32::from(d != 0);
    }
}

/// `dst[i] = cur[i] - prev[i] - dmin`, truncated.
#[inline(always)]
fn delta_pairs(dst: &mut [u32], cur: &[i64], prev: &[i64], dmin: i64) {
    for ((d, &cur), &prev) in dst.iter_mut().zip(cur).zip(prev) {
        *d = (cur as u64).wrapping_sub(prev as u64).wrapping_sub(dmin as u64) as u32;
    }
}

/// Splits the bytes of `vals[from..]` into the 8 planes of `planes`.
#[inline(always)]
fn bss_encode_from(vals: &[f64], planes: &mut [u8], from: usize) {
    let n = vals.len();
    for (i, v) in vals.iter().enumerate().skip(from) {
        for (b, byte) in v.to_le_bytes().into_iter().enumerate() {
            planes[b * n + i] = byte;
        }
    }
}

#[inline(always)]
fn lut_hit(lutbits: &[u64], x: u32) -> bool {
    (lutbits[(x >> 6) as usize] >> (x & 63)) & 1 != 0
}

// ---------------------------------------------------------------------------
// Scalar reference kernels
// ---------------------------------------------------------------------------

#[inline(always)]
fn for_i64_scalar<T: Copy>(src: &[T], base: i64, dst: &mut [i64], widen: impl Fn(T) -> u64) {
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = (base as u64).wrapping_add(widen(s)) as i64;
    }
}

pub fn for_i64_u8_scalar(src: &[u8], base: i64, dst: &mut [i64]) {
    for_i64_scalar(src, base, dst, u64::from);
}

pub fn for_i64_u16_scalar(src: &[u16], base: i64, dst: &mut [i64]) {
    for_i64_scalar(src, base, dst, u64::from);
}

pub fn for_i64_u32_scalar(src: &[u32], base: i64, dst: &mut [i64]) {
    for_i64_scalar(src, base, dst, u64::from);
}

pub fn for_i64_u64_scalar(src: &[u64], base: i64, dst: &mut [i64]) {
    for_i64_scalar(src, base, dst, |x| x);
}

pub fn for_i64_sel_u64_scalar(src: &[u64], idx: &[u32], base: i64, dst: &mut [i64]) {
    for (d, &i) in dst.iter_mut().zip(idx) {
        *d = (base as u64).wrapping_add(src[i as usize]) as i64;
    }
}

pub fn unpack32_scalar(src: &[u32], width: u32, rows: u32, base: u32, dst: &mut [u32]) {
    if rows == 0 {
        return;
    }
    if width == 0 {
        let total = (rows as usize * 32).min(dst.len());
        dst[..total].fill(base);
        return;
    }
    let mask = width_mask(width);
    let src_g = src[..packed_u32_len(rows, width)].as_chunks::<32>().0;
    let dst_g = dst[..rows as usize * 32].as_chunks_mut::<32>().0;
    for_packed_rows(width, rows, |at, out, shift, cross| {
        let (g0, d) = (&src_g[at], &mut dst_g[out]);
        if cross {
            let g1 = &src_g[at + 1];
            for l in 0..32usize {
                let x = (g0[l] >> shift) | (g1[l] << (32 - shift));
                d[l] = base.wrapping_add(x & mask);
            }
        } else {
            for l in 0..32usize {
                d[l] = base.wrapping_add((g0[l] >> shift) & mask);
            }
        }
    });
}

pub fn pack32_scalar(src: &[u32], width: u32, rows: u32, dst: &mut [u32]) {
    if width == 0 || rows == 0 {
        return;
    }
    let mask = width_mask(width);
    let plen = packed_u32_len(rows, width);
    dst[..plen].fill(0);
    let src_g = src[..rows as usize * 32].as_chunks::<32>().0;
    let dst_g = dst[..plen].as_chunks_mut::<32>().0;
    for_packed_rows(width, rows, |at, from, shift, cross| {
        let s = &src_g[from];
        for l in 0..32usize {
            dst_g[at][l] |= (s[l] & mask) << shift;
        }
        if cross {
            for l in 0..32usize {
                dst_g[at + 1][l] |= (s[l] & mask) >> (32 - shift);
            }
        }
    });
}

pub fn prefix32_scalar(a: &[u32], dst: &mut [u32], first: u32, add: u32) {
    let n = a.len().min(dst.len());
    if n == 0 {
        return;
    }
    let mut run = first;
    dst[0] = run;
    for i in 1..n {
        run = run.wrapping_add(a[i]).wrapping_add(add);
        dst[i] = run;
    }
}

pub fn prefix64_scalar(a: &[u32], dst: &mut [i64], first: i64, add: i64) {
    let n = a.len().min(dst.len());
    if n == 0 {
        return;
    }
    let mut run = first as u64;
    let add_u = add as u64;
    dst[0] = run as i64;
    for i in 1..n {
        run = run.wrapping_add(u64::from(a[i])).wrapping_add(add_u);
        dst[i] = run as i64;
    }
}

pub fn max32_scalar(a: &[u32]) -> u32 {
    let mut m = 0u32;
    for &x in a {
        if x > m {
            m = x;
        }
    }
    m
}

pub fn i64_stats_delta_scalar(v: &[i64]) -> I64StatsDelta {
    let n = v.len();
    if n <= 1 {
        let x = if n == 1 { v[0] } else { 0 };
        return I64StatsDelta { min: x, max: x, dmin: 0, dmax: 0, nruns: n as u32 };
    }
    let mut s = I64StatsDelta { min: v[0], max: v[0], dmin: i64::MAX, dmax: i64::MIN, nruns: 1 };
    stats_from(&mut s, v, 1);
    s
}

pub fn sub_base_u32_scalar(v: &[i64], base: i64, dst: &mut [u32]) {
    let n = v.len().min(dst.len());
    let b = base as u64;
    for i in 0..n {
        dst[i] = (v[i] as u64).wrapping_sub(b) as u32;
    }
}

pub fn delta_u32_scalar(v: &[i64], dmin: i64, dst: &mut [u32]) {
    let n = v.len().min(dst.len());
    if n == 0 {
        return;
    }
    dst[0] = 0;
    delta_pairs(&mut dst[1..n], &v[1..n], &v[..n - 1], dmin);
}

pub fn bss_encode_f8_scalar(vals: &[f64], planes: &mut [u8]) {
    bss_encode_from(vals, planes, 0);
}

pub fn bss_decode_f8_scalar(planes: &[u8], nvals: usize, k0: usize, out: &mut [f64]) {
    for (i, slot) in out.iter_mut().enumerate() {
        let mut bytes = [0u8; 8];
        for b in 0..8usize {
            bytes[b] = planes[b * nvals + k0 + i];
        }
        *slot = f64::from_le_bytes(bytes);
    }
}

pub fn alprd_decode_f8_scalar(
    codes: &[u8],
    rights: &[u8],
    dict: &[u16; 8],
    nd: u8,
    rb: u8,
    tz: u8,
    k0: usize,
    out: &mut [f64],
) -> bool {
    for (i, slot) in out.iter_mut().enumerate() {
        let row = (k0 + i) as u64;
        let code = alprd_bits_scalar(codes, row * 3, 3);
        if code >= u64::from(nd) {
            return false;
        }
        let right = alprd_bits_scalar(rights, row * u64::from(rb), rb);
        let u = ((u64::from(dict[code as usize]) << rb) | right) << tz;
        *slot = f64::from_bits(u);
    }
    true
}

pub fn alp_f8_from_keys_scalar(a: &mut [i64]) {
    for slot in a.iter_mut() {
        let k = *slot;
        *slot = ((k as u64) ^ ((k >> 63) as u64 >> 1)) as i64;
    }
}

pub fn range_u8_scalar(a: &[u8], lo: u8, span: u8, bits: &mut [u64]) {
    scalar_words(a, bits, |x| x.wrapping_sub(lo) <= span);
}

pub fn range_u16_scalar(a: &[u16], lo: u16, span: u16, bits: &mut [u64]) {
    scalar_words(a, bits, |x| x.wrapping_sub(lo) <= span);
}

pub fn range_u32_scalar(a: &[u32], lo: u32, span: u32, bits: &mut [u64]) {
    scalar_words(a, bits, |x| x.wrapping_sub(lo) <= span);
}

pub fn range_u64_scalar(a: &[u64], lo: u64, span: u64, bits: &mut [u64]) {
    scalar_words(a, bits, |x| x.wrapping_sub(lo) <= span);
}

pub fn lut_u32_scalar(a: &[u32], lutbits: &[u64], bits: &mut [u64]) {
    scalar_words(a, bits, |x| lut_hit(lutbits, x));
}

pub fn zone_range_scalar(mn: &[i64], mx: &[i64], lo: i64, hi: i64, keep: &mut [u64]) {
    let n = mn.len().min(mx.len());
    for ((slot, mn), mx) in keep.iter_mut().zip(mn[..n].chunks(64)).zip(mx[..n].chunks(64)) {
        *slot = pack_word(mn.iter().zip(mx).map(|(&mn, &mx)| !(mx < lo || mn > hi)));
    }
}

pub fn zone_notnull_scalar(nnull: &[u32], nvals: &[u32], keep: &mut [u64]) {
    let n = nnull.len().min(nvals.len());
    for (w, ((slot, nnull), nvals)) in keep.iter_mut().zip(nnull[..n].chunks(64)).zip(nvals[..n].chunks(64)).enumerate()
    {
        *slot &= pack_word(nnull.iter().zip(nvals).map(|(a, b)| a != b)) | !bit_tail_mask(n, w);
    }
}

#[inline(always)]
fn zone_set_by(sets: &[[u64; 4]], keep: &mut [u64], hit: impl Fn(&[u64; 4]) -> bool) {
    for (w, (slot, zones)) in keep.iter_mut().zip(sets.chunks(64)).enumerate() {
        *slot &= pack_word(zones.iter().map(&hit)) | !bit_tail_mask(sets.len(), w);
    }
}

pub fn zone_set_scalar(sets: &[[u64; 4]], probe: &[u64; 4], keep: &mut [u64]) {
    zone_set_by(sets, keep, |set| set.iter().zip(probe).any(|(a, b)| a & b != 0));
}

// ---------------------------------------------------------------------------
// Public dispatched wrappers
// ---------------------------------------------------------------------------

pub fn unpack32(src: &[u32], width: u32, rows: u32, base: u32, dst: &mut [u32]) {
    dispatch!(
        unpack32_scalar(src, width, rows, base, dst),
        x86 use_avx512 => unpack32_avx512,
        x86 use_avx2 => unpack32_avx2
    )
}

pub fn pack32(src: &[u32], width: u32, rows: u32, dst: &mut [u32]) {
    dispatch!(
        pack32_scalar(src, width, rows, dst),
        x86 use_avx512 => pack32_avx512,
        x86 use_avx2 => pack32_avx2
    )
}

pub fn prefix32(a: &[u32], dst: &mut [u32], first: u32, add: u32) {
    dispatch!(prefix32_scalar(a, dst, first, add), x86 use_avx2 => prefix32_avx2)
}

pub fn prefix64(a: &[u32], dst: &mut [i64], first: i64, add: i64) {
    dispatch!(prefix64_scalar(a, dst, first, add), x86 use_avx2 => prefix64_avx2)
}

pub fn max32(a: &[u32]) -> u32 {
    dispatch!(
        max32_scalar(a),
        x86 use_avx512 => max32_avx512,
        x86 use_avx2 => max32_avx2,
        neon use_neon => max32_neon
    )
}

pub fn i64_stats_delta(v: &[i64]) -> I64StatsDelta {
    dispatch!(i64_stats_delta_scalar(v), x86 use_avx2 => i64_stats_delta_avx2)
}

pub fn sub_base_u32(v: &[i64], base: i64, dst: &mut [u32]) {
    dispatch!(sub_base_u32_scalar(v, base, dst), x86 use_avx2 => sub_base_u32_avx2)
}

pub fn delta_u32(v: &[i64], dmin: i64, dst: &mut [u32]) {
    dispatch!(delta_u32_scalar(v, dmin, dst), x86 use_avx2 => delta_u32_avx2)
}

pub fn bss_encode_f8(vals: &[f64], planes: &mut [u8]) {
    dispatch!(bss_encode_f8_scalar(vals, planes), x86 use_avx2 => bss_encode_f8_avx2)
}

pub fn bss_decode_f8(planes: &[u8], nvals: usize, k0: usize, out: &mut [f64]) {
    dispatch!(bss_decode_f8_scalar(planes, nvals, k0, out), x86 use_avx2 => bss_decode_f8_avx2)
}

pub fn alprd_decode_f8(
    codes: &[u8],
    rights: &[u8],
    dict: &[u16; 8],
    nd: u8,
    rb: u8,
    tz: u8,
    k0: usize,
    out: &mut [f64],
) -> bool {
    dispatch!(
        alprd_decode_f8_scalar(codes, rights, dict, nd, rb, tz, k0, out),
        x86 use_avx2 => alprd_decode_f8_avx2
    )
}

pub fn range_u8(a: &[u8], lo: u8, span: u8, bits: &mut [u64]) {
    dispatch!(
        range_u8_scalar(a, lo, span, bits),
        x86 use_avx512 => range_u8_avx512,
        x86 use_avx2 => range_u8_avx2,
        neon use_neon => range_u8_neon
    )
}

pub fn range_u32(a: &[u32], lo: u32, span: u32, bits: &mut [u64]) {
    dispatch!(
        range_u32_scalar(a, lo, span, bits),
        x86 use_avx512 => range_u32_avx512,
        x86 use_avx2 => range_u32_avx2
    )
}

pub fn lut_u32(a: &[u32], lutbits: &[u64], bits: &mut [u64]) {
    dispatch!(lut_u32_scalar(a, lutbits, bits), x86 use_avx2 => lut_u32_avx2)
}

pub fn zone_range(mn: &[i64], mx: &[i64], lo: i64, hi: i64, keep: &mut [u64]) {
    dispatch!(
        zone_range_scalar(mn, mx, lo, hi, keep),
        x86 use_avx512 => zone_range_avx512,
        x86 use_avx2 => zone_range_avx2
    )
}

pub fn zone_notnull(nnull: &[u32], nvals: &[u32], keep: &mut [u64]) {
    dispatch!(
        zone_notnull_scalar(nnull, nvals, keep),
        x86 use_avx512 => zone_notnull_avx512,
        x86 use_avx2 => zone_notnull_avx2
    )
}

/// Clears bit `i` of `keep` when `sets[i]` and `probe` have no bit in common.
pub fn zone_set(sets: &[[u64; 4]], probe: &[u64; 4], keep: &mut [u64]) {
    dispatch!(zone_set_scalar(sets, probe, keep), x86 use_avx2 => zone_set_avx2)
}

#[inline]
fn hpack_range_scalar(_packed: &[u8], _bits: u32, _n: u32, _a: u32, _span: u32, _dst: &mut [u64]) -> u32 {
    0
}

#[inline]
fn hpack_bitmap_scalar(_packed: &[u8], _bits: u32, _n: u32, _bm: &[u64], _lim: u64, _dst: &mut [u64]) -> u32 {
    0
}

#[inline]
fn hpack_set_scalar(_packed: &[u8], _bits: u32, _n: u32, _vals: &[u32], _dst: &mut [u64]) -> u32 {
    0
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers for `u.wrapping_sub(a) <= span`.
pub fn hpack_range(packed: &[u8], bits: u32, n: u32, a: u32, span: u32, dst: &mut [u64]) -> u32 {
    dispatch!(hpack_range_scalar(packed, bits, n, a, span, dst), x86 use_avx2 => hpack_range_avx2)
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers against bitmap `bm` (valid up to `lim`).
pub fn hpack_bitmap(packed: &[u8], bits: u32, n: u32, bm: &[u64], lim: u64, dst: &mut [u64]) -> u32 {
    dispatch!(hpack_bitmap_scalar(packed, bits, n, bm, lim, dst), x86 use_avx2 => hpack_bitmap_avx2)
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers for membership in `vals` (up to 16 keys).
pub fn hpack_set(packed: &[u8], bits: u32, n: u32, vals: &[u32], dst: &mut [u64]) -> u32 {
    dispatch!(hpack_set_scalar(packed, bits, n, vals, dst), x86 use_avx2 => hpack_set_avx2)
}
