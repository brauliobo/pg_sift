//! BM25 BMW128 upper-bound and TID threshold counting kernels.
//!
//! All floating-point kernels strictly avoid FMA (`-ffp-contract=off` parity) so
//! scalar, AVX2, and NEON paths produce bit-identical IEEE-754 results.

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::bmw128_ub_neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{bmw128_ub_avx2, tids_below_avx2, tids_below_avx512};

/// 128-doc Block-Max WAND header for `SiftBmw128`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Bmw128 {
    pub max_tf: u8,
    pub flags: u8,
    pub min_dl: u16,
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
