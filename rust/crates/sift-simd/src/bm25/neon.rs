//! AArch64 NEON BM25 kernels.

use super::{Bmw128, bmw128_ub_scalar, tids_below_scalar, ub_accum_scalar};
use crate::blocks::map_chunks;
use crate::vec_neon::{load_bmw128, load_f32, load_u64, store_f32};

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn bmw128_ub_neon(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    use core::arch::aarch64::{
        vaddq_f32, vandq_u32, vbslq_f32, vcgtq_f32, vcvtq_f32_u32, vdivq_f32, vdupq_n_f32, vdupq_n_u32, vmaxq_f32,
        vmaxvq_f32, vmulq_f32, vshrq_n_u32,
    };
    let (blocks, rest) = arr.as_chunks::<4>();
    let vff = vdupq_n_u32(0xFF);
    let vk1_1mb = vdupq_n_f32(k1_1mb);
    let vk1_b_inv = vdupq_n_f32(k1_b_inv);
    let vw = vdupq_n_f32(w_scale);
    let vzero = vdupq_n_f32(0.0);
    let mut vbest = vzero;
    for b in blocks {
        let raw = load_bmw128(b);
        let tf = vcvtq_f32_u32(vandq_u32(raw, vff));
        let dl = vcvtq_f32_u32(vshrq_n_u32::<16>(raw));
        let denom = vaddq_f32(vaddq_f32(tf, vk1_1mb), vmulq_f32(vk1_b_inv, dl));
        let s = vbslq_f32(vcgtq_f32(denom, vzero), vdivq_f32(vmulq_f32(vw, tf), denom), vw);
        vbest = vmaxq_f32(vbest, s);
    }
    let best = vmaxvq_f32(vbest);
    let tail = bmw128_ub_scalar(rest, k1_1mb, k1_b_inv, w_scale);
    if tail > best { tail } else { best }
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn tids_below_neon(tids: &[u64], lim: u64) -> u32 {
    use core::arch::aarch64::{vaddvq_u64, vcltq_u64, vdupq_n_u64, vsubq_u64};
    let (blocks, rest) = tids.as_chunks::<2>();
    let vlim = vdupq_n_u64(lim);
    let mut acc = vdupq_n_u64(0);
    for b in blocks {
        acc = vsubq_u64(acc, vcltq_u64(load_u64(b), vlim));
    }
    vaddvq_u64(acc) as u32 + tids_below_scalar(rest, lim)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub fn ub_accum_neon(ub: &mut [f32], bounds: &[u8], w: f32) {
    use core::arch::aarch64::{vaddq_f32, vdupq_n_f32, vmulq_f32};
    let vw = vdupq_n_f32(w);
    let block = |bp: &[u8; 4], u: &mut [f32; 4]| {
        let b = [f32::from(bp[0]), f32::from(bp[1]), f32::from(bp[2]), f32::from(bp[3])];
        store_f32(u, vaddq_f32(load_f32(u), vmulq_f32(vw, load_f32(&b))));
    };
    map_chunks(bounds, ub, block, |bp, u| ub_accum_scalar(u, bp, w));
}
