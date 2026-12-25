//! AArch64 NEON BM25 kernels.

use super::{
    Bmw128, ascii_fold_lower_scalar, ascii_fold_upper_scalar, bm25_score_batch_scalar,
    bmw128_ub_scalar, expand_dl_scalar, sum_u8_scalar, utf8_continuations,
};
use crate::blocks::{map_chunks, zip_chunks};
use crate::vec_neon::{load_u8, store_u8};

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn ascii_fold_lower_neon(src: &[u8], dst: &mut [u8]) -> bool {
    use core::arch::aarch64::{vandq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8, vmaxvq_u8, vorrq_u8};
    let va = vdupq_n_u8(b'A');
    let vz = vdupq_n_u8(b'Z');
    let b20 = vdupq_n_u8(0x20);
    let mut any_hi = vdupq_n_u8(0);
    let block = |s: &[u8; 16], d: &mut [u8; 16]| {
        let v = load_u8(s);
        let is_up = vandq_u8(vcgeq_u8(v, va), vcleq_u8(v, vz));
        any_hi = vorrq_u8(any_hi, v);
        store_u8(d, vorrq_u8(v, vandq_u8(is_up, b20)));
    };
    let tail_hi = map_chunks(src, dst, block, ascii_fold_lower_scalar);
    ((vmaxvq_u8(any_hi) & 0x80) != 0) | tail_hi
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn ascii_fold_upper_neon(src: &[u8], dst: &mut [u8]) {
    use core::arch::aarch64::{vandq_u8, vbicq_u8, vcgeq_u8, vcleq_u8, vdupq_n_u8};
    let va = vdupq_n_u8(b'a');
    let vz = vdupq_n_u8(b'z');
    let b20 = vdupq_n_u8(0x20);
    let block = |s: &[u8; 16], d: &mut [u8; 16]| {
        let v = load_u8(s);
        let is_lo = vandq_u8(vcgeq_u8(v, va), vcleq_u8(v, vz));
        store_u8(d, vbicq_u8(v, vandq_u8(is_lo, b20)));
    };
    map_chunks(src, dst, block, ascii_fold_upper_scalar);
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn utf8_len_neon(bytes: &[u8]) -> u32 {
    use core::arch::aarch64::{vaddvq_u8, vcltq_s8, vdupq_n_s8, vreinterpretq_s8_u8, vshrq_n_u8};
    let bound = vdupq_n_s8(-0x40);
    let (blocks, rest) = bytes.as_chunks::<16>();
    let mut cont = 0u32;
    for block in blocks {
        let m = vcltq_s8(vreinterpretq_s8_u8(load_u8(block)), bound);
        cont += u32::from(vaddvq_u8(vshrq_n_u8::<7>(m)));
    }
    (bytes.len() as u32) - cont - utf8_continuations(rest)
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn sum_u8_neon(p: &[u8]) -> u32 {
    use core::arch::aarch64::{vaddvq_u32, vdupq_n_u32, vpadalq_u16, vpaddlq_u8};
    let (blocks, rest) = p.as_chunks::<16>();
    let mut acc = vdupq_n_u32(0);
    for block in blocks {
        acc = vpadalq_u16(acc, vpaddlq_u8(load_u8(block)));
    }
    vaddvq_u32(acc).wrapping_add(sum_u8_scalar(rest))
}

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn expand_dl_neon(dst: &mut [u16], src: &[u8], n: usize, bits: u8) {
    use core::arch::aarch64::{
        vand_u8, vdup_n_u8, vget_low_u8, vld1_u8, vld1q_u8, vmovl_high_u8, vmovl_u8, vshr_n_u8,
        vst1q_u16, vzip_u8,
    };
    let n = n.min(dst.len());
    let mut i = 0usize;
    if bits == 8 {
        while i + 16 <= n {
            // SAFETY: `i + 16 <= n`.
            unsafe {
                let v = vld1q_u8(src.as_ptr().add(i));
                vst1q_u16(dst.as_mut_ptr().add(i), vmovl_u8(vget_low_u8(v)));
                vst1q_u16(dst.as_mut_ptr().add(i + 8), vmovl_high_u8(v));
            }
            i += 16;
        }
    } else {
        let nib = vdup_n_u8(15);
        while i + 16 <= n {
            // SAFETY: `i + 16 <= n` guarantees 8 bytes in `src[i/2..]` and 16 `u16`s in `dst[i..]`.
            unsafe {
                let b = vld1_u8(src.as_ptr().add(i >> 1));
                let z = vzip_u8(vand_u8(b, nib), vshr_n_u8::<4>(b));
                vst1q_u16(dst.as_mut_ptr().add(i), vmovl_u8(z.0));
                vst1q_u16(dst.as_mut_ptr().add(i + 8), vmovl_u8(z.1));
            }
            i += 16;
        }
    }
    expand_dl_scalar(
        &mut dst[i..n],
        &src[if bits == 8 { i } else { i >> 1 }..],
        n - i,
        bits,
    );
}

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

/// # Safety
/// Caller must ensure the required AArch64 NEON/CRC features are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "neon")]
pub unsafe fn bm25_score_batch_neon(scores: &mut [f32], tf: &[u8], knorm: &[f32], w: f32) {
    use core::arch::aarch64::{
        vaddq_f32, vcvtq_f32_u32, vdivq_f32, vdupq_n_f32, vld1q_f32, vld1q_u32, vmulq_f32,
        vst1q_f32,
    };
    let vw = vdupq_n_f32(w);
    let block = |scores: &mut [f32; 4], tf: &[u8; 4], knorm: &[f32; 4]| {
        let tf = tf.map(u32::from);
        // SAFETY: `tf`, `knorm` and `scores` are arrays of 4 lanes.
        unsafe {
            let t = vcvtq_f32_u32(vld1q_u32(tf.as_ptr()));
            let x = vdivq_f32(t, vaddq_f32(t, vld1q_f32(knorm.as_ptr())));
            vst1q_f32(
                scores.as_mut_ptr(),
                vaddq_f32(vld1q_f32(scores.as_ptr()), vmulq_f32(vw, x)),
            );
        }
    };
    zip_chunks(scores, tf, knorm, block, |scores, tf, knorm| {
        bm25_score_batch_scalar(scores, tf, knorm, w)
    });
}
