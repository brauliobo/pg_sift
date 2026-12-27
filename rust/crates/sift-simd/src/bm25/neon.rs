//! AArch64 NEON BM25 upper-bound kernel.

use super::{Bmw128, bmw128_ub_scalar};

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bmw128_ub_neon(arr: &[Bmw128], k1_1mb: f32, k1_b_inv: f32, w_scale: f32) -> f32 {
    use core::arch::aarch64::{
        vaddq_f32, vandq_u32, vbslq_f32, vcgtq_f32, vcvtq_f32_u32, vdivq_f32, vdupq_n_f32,
        vdupq_n_u32, vld1q_u32, vmaxq_f32, vmaxvq_f32, vmulq_f32, vshrq_n_u32,
    };
    let n = arr.len();
    let vff = vdupq_n_u32(0xFF);
    let vk1_1mb = vdupq_n_f32(k1_1mb);
    let vk1_b_inv = vdupq_n_f32(k1_b_inv);
    let vw = vdupq_n_f32(w_scale);
    let vzero = vdupq_n_f32(0.0);
    let mut vbest = vzero;
    let mut i = 0usize;
    while i + 4 <= n {
        // SAFETY: `Bmw128` is `#[repr(C)]` 4 bytes; `i + 4 <= n` guarantees 16 bytes readable.
        let raw = unsafe { vld1q_u32(arr.as_ptr().add(i).cast::<u32>()) };
        let tf = vcvtq_f32_u32(vandq_u32(raw, vff));
        let dl = vcvtq_f32_u32(vshrq_n_u32::<16>(raw));
        let denom = vaddq_f32(vaddq_f32(tf, vk1_1mb), vmulq_f32(vk1_b_inv, dl));
        let s = vbslq_f32(
            vcgtq_f32(denom, vzero),
            vdivq_f32(vmulq_f32(vw, tf), denom),
            vw,
        );
        vbest = vmaxq_f32(vbest, s);
        i += 4;
    }
    let mut best = vmaxvq_f32(vbest);
    let tail = bmw128_ub_scalar(&arr[i..], k1_1mb, k1_b_inv, w_scale);
    if tail > best {
        best = tail;
    }
    best
}
