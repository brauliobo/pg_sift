//! BM25 BMW128 upper-bound, posting-list, and term-frequency kernels.
//!
//! All floating-point kernels strictly avoid FMA (`-ffp-contract=off` parity) so
//! scalar, AVX2, AVX-512, and NEON paths produce bit-identical IEEE-754 results.

use crate::bits::bits_from_slice;
use crate::popcount_u64;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
mod tf;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::{bmw128_ub_neon, tids_below_neon, ub_accum_neon};
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub use tf::EXPAND;
use tf::position_after;
pub use tf::{TF_BLOCK, TF_PAD, TfPosition, TfRun, TfStreams, tf_decode_scalar};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{
    and_wide_avx2, bmw128_ub_avx2, expand_pdep_avx2, om_scan_avx2, om_scan_avx512, tf_decode_avx2, tf_decode_avx512,
    tids_below_avx2, tids_below_avx512, ub_accum_avx2, ub_accum_avx512,
};

/// 128-doc Block-Max WAND header for `SiftBmw128`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bmw128 {
    pub max_tf: u8,
    pub flags: u8,
    pub min_dl: u16,
}

impl Bmw128 {
    pub const WIRE_SIZE: usize = 4;

    pub fn to_le_bytes(self) -> [u8; 4] {
        let mut out = [0u8; 4];
        out[0] = self.max_tf;
        out[1] = self.flags;
        out[2..4].copy_from_slice(&self.min_dl.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 4]) -> Self {
        Self { max_tf: src[0], flags: src[1], min_dl: u16::from_le_bytes([src[2], src[3]]) }
    }
}

#[inline(always)]
pub(super) const fn nbits64(x: u64) -> u32 {
    if x == 0 { 0 } else { 64 - x.leading_zeros() }
}

/// Upper-bound reduction over 128-doc BMW headers (strictly non-FMA IEEE `f32`).
pub fn bmw128_ub_scalar(arr: &[[u8; Bmw128::WIRE_SIZE]], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    let mut best = 0.0f32;
    for item in arr.iter().map(|&record| Bmw128::from_le_bytes(record)) {
        let tf = f32::from(item.max_tf);
        let denom = (tf + k1_1mb) + (k1_b_inv * f32::from(item.min_dl));
        let s = if denom > 0.0 { (w_scale * tf) / denom } else { w_scale };
        if s > best {
            best = s;
        }
    }
    best
}

/// Counts entries in `tids` strictly less than `lim`.
pub fn tids_below_scalar(tids: &[u64], lim: u64) -> u32 {
    tids.iter().map(|&t| u32::from(t < lim)).sum()
}

#[inline(always)]
pub(super) fn om_scan_from(om: &[u64], start: usize, mut c: u32, mut hi: u32) -> (u32, u32) {
    for (offset, &w) in om.iter().enumerate() {
        if w != 0 {
            let top = (((start + offset) as u32) & 7) * 64 + nbits64(w);
            c += popcount_u64(w);
            hi = hi.max(top);
        }
    }
    (c, hi)
}

/// Counts set bits in an offset-mask word slice and returns `(count, max_bit_in_page_group)`.
pub fn om_scan_scalar(om: &[u64]) -> (u32, u32) {
    om_scan_from(om, 0, 0, 1)
}

/// Accumulates `ub[i] += w * f32::from(bounds[i])` without FMA.
pub fn ub_accum_scalar(ub: &mut [f32], bounds: &[u8], w: f32) {
    for (u, &b) in ub.iter_mut().zip(bounds) {
        *u += w * f32::from(b);
    }
}

/// Inputs to [`expand_pdep`] passed as one reference so the kernel stays in registers.
#[derive(Copy, Clone, Debug)]
pub struct ExpandPdep<'a> {
    pub mask: &'a [u64],
    pub base: &'a [u64],
    pub rankbits: &'a [u64],
    pub pos: u32,
}

/// Expands `input.rankbits` from bit `input.pos` into the set positions of `input.base`, masked by `input.mask`,
/// returning total set bits.
pub fn expand_pdep_scalar(dst: &mut [u64], input: &ExpandPdep<'_>) -> u32 {
    let mut pos = input.pos;
    let mut left = 0u32;
    for ((o, &m), &b) in dst.iter_mut().zip(input.mask).zip(input.base) {
        let mut bm = b;
        let cnt = popcount_u64(bm);
        let mut src = if cnt == 0 { 0 } else { bits_from_slice(input.rankbits, pos) };
        pos = pos.wrapping_add(cnt);
        let mut r = 0u64;
        while bm != 0 {
            if (src & 1) != 0 {
                r |= bm & bm.wrapping_neg();
            }
            bm &= bm - 1;
            src >>= 1;
        }
        let v = r & m;
        *o = v;
        left += popcount_u64(v);
    }
    left
}

/// Bytewise `dst[i] = a[i] & b[i]`, returning whether any output byte is non-zero.
pub fn and_wide_scalar(dst: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    let n = dst.len().min(a.len()).min(b.len());
    let (d8, dr) = dst[..n].as_chunks_mut::<8>();
    let (a8, ar) = a[..n].as_chunks::<8>();
    let (b8, br) = b[..n].as_chunks::<8>();
    let mut acc = 0u64;
    for ((d, a), b) in d8.iter_mut().zip(a8).zip(b8) {
        let x = u64::from_le_bytes(*a) & u64::from_le_bytes(*b);
        *d = x.to_le_bytes();
        acc |= x;
    }
    for ((d, &a), &b) in dr.iter_mut().zip(ar).zip(br) {
        let x = a & b;
        *d = x;
        acc |= u64::from(x);
    }
    acc != 0
}

pub fn bmw128_ub(arr: &[[u8; Bmw128::WIRE_SIZE]], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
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
        x86 use_avx2 => tids_below_avx2,
        neon use_neon => tids_below_neon
    )
}

pub fn om_scan(om: &[u64]) -> (u32, u32) {
    dispatch!(
        om_scan_scalar(om),
        x86 use_avx512_vpopcnt => om_scan_avx512,
        x86 use_avx2 => om_scan_avx2
    )
}

pub fn ub_accum(ub: &mut [f32], bounds: &[u8], w: f32) {
    dispatch!(
        ub_accum_scalar(ub, bounds, w),
        x86 use_avx512 => ub_accum_avx512,
        x86 use_avx2 => ub_accum_avx2,
        neon use_neon => ub_accum_neon
    )
}

pub fn expand_pdep(dst: &mut [u64], input: &ExpandPdep<'_>) -> u32 {
    dispatch!(
        expand_pdep_scalar(dst, input),
        x86 use_avx2_bmi2_fast => expand_pdep_avx2
    )
}

pub fn and_wide(dst: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    dispatch!(and_wide_scalar(dst, a, b), x86 use_avx2 => and_wide_avx2)
}

type TfKernel = unsafe fn(TfRun);

fn tf_kernel() -> TfKernel {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        let cpu = crate::cpu::cpu_state();
        if cpu.use_avx512_vbmi2() {
            return tf_decode_avx512;
        }
        if cpu.use_avx2() {
            return tf_decode_avx2;
        }
    }
    tf_decode_scalar
}

/// Decodes `count` frequencies with the widest kernel the CPU has and returns where the next one is. `frequencies` has
/// room for whole blocks of [`TF_BLOCK`], and [`TF_PAD`] bytes follow what each stream needs; else this panics.
pub fn tf_decode(frequencies: &mut [u8], streams: TfStreams<'_>, mut at: TfPosition, count: u32) -> TfPosition {
    let end = position_after(streams, at, count as usize);
    let run = TfRun {
        frequencies: frequencies[..(count as usize).next_multiple_of(TF_BLOCK)].as_mut_ptr(),
        ones: streams.ones.as_ptr(),
        nibbles: streams.nibbles.as_ptr(),
        escapes: streams.escapes.as_ptr(),
        position: &raw mut at,
        count,
    };
    // SAFETY: `position_after` checked the padding of each stream, and `frequencies` holds whole blocks.
    unsafe { tf_kernel()(run) };
    debug_assert_eq!(at, end);
    at
}
