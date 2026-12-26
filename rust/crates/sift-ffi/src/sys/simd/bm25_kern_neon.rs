//! AArch64 NEON BM25 scoring kernels replacing `src/bm25/kernels/neon.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]

use core::arch::aarch64::*;
use core::ffi::c_int;

use super::bm25_kern::{
    LUT_EXPAND, SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftBm25, SiftBm25Kernels,
    attr_mask_scalar_rs, bm25_for_each_knorm_byte, bm25_one, bm25_sel_scalar_rs,
    bm25_ub_accum_loop, expand_scalar_rs, select_gt_scalar_rs, tf_decode_scalar_rs,
    ub_accum_scalar_rs, vm_scalar_rs,
};

#[inline(always)]
unsafe fn neon_movemask64(v0: uint8x16_t, v1: uint8x16_t, v2: uint8x16_t, v3: uint8x16_t) -> u64 {
    static BIT: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    // SAFETY: NEON is baseline on AArch64.
    unsafe {
        let b = vld1q_u8(BIT.as_ptr());
        let p0 = vpaddq_u8(vandq_u8(v0, b), vandq_u8(v1, b));
        let p1 = vpaddq_u8(vandq_u8(v2, b), vandq_u8(v3, b));
        let q = vpaddq_u8(p0, p1);
        let r = vpaddq_u8(q, q);
        vgetq_lane_u64::<0>(vreinterpretq_u64_u8(r))
    }
}

#[inline(always)]
unsafe fn bytes_nz_neon(pm: *const u64) -> u64 {
    let b = pm.cast::<u8>();
    // SAFETY: `pm` holds 64 bytes.
    unsafe {
        !neon_movemask64(
            vceqzq_u8(vld1q_u8(b)),
            vceqzq_u8(vld1q_u8(b.add(16))),
            vceqzq_u8(vld1q_u8(b.add(32))),
            vceqzq_u8(vld1q_u8(b.add(48))),
        )
    }
}

#[inline(always)]
unsafe fn lanes4_neon(k: u32) -> uint32x4_t {
    static BIT: [u32; 4] = [1, 2, 4, 8];
    // SAFETY: NEON baseline.
    unsafe { vtstq_u32(vdupq_n_u32(k), vld1q_u32(BIT.as_ptr())) }
}

#[inline(always)]
unsafe fn accum4_neon(scores: *mut f32, knorm: *const f32, w: float32x4_t, t: float32x4_t, k: u32) {
    // SAFETY: NEON baseline; `scores` and `knorm` have 4 floats.
    unsafe {
        let l = lanes4_neon(k);
        let s = vld1q_f32(scores);
        let u = vbslq_f32(l, t, vdupq_n_f32(1.0));
        let n = vreinterpretq_f32_u32(vandq_u32(l, vreinterpretq_u32_f32(vld1q_f32(knorm))));
        vst1q_f32(
            scores,
            vbslq_f32(
                l,
                vaddq_f32(s, vmulq_f32(w, vdivq_f32(u, vaddq_f32(u, n)))),
                s,
            ),
        );
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_accum_neon(
    scores: *mut f32,
    mask: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    let mut r = 0usize;
    // SAFETY: NEON baseline; caller guarantees valid buffers.
    unsafe {
        let vw = vdupq_n_f32(w);
        for p in 0..(npages.max(0) as usize) {
            let mut nz = bytes_nz_neon(mask.add(p * SIFT_OFFMASK_WORDS));
            while nz != 0 {
                let s = p * SIFT_KERN_SLOTS + (nz.trailing_zeros() as usize) * 8;
                let k = ((*mask.add(s >> 6) >> (s & 63)) & 0xFF) as u32;
                if k.count_ones() <= 2 {
                    let mut m = k;
                    let mut j = 0usize;
                    while m != 0 {
                        let b = m.trailing_zeros() as usize;
                        let t = if tf.is_null() { 1 } else { *tf.add(r + j) };
                        *scores.add(s + b) += bm25_one(w, t, *knorm.add(s + b));
                        m &= m - 1;
                        j += 1;
                    }
                } else {
                    let (t0, t1) = if tf.is_null() {
                        (vdupq_n_f32(1.0), vdupq_n_f32(1.0))
                    } else {
                        let t = vmovl_u8(vqtbl1_u8(
                            vcombine_u8(vld1_u8(tf.add(r)), vdup_n_u8(0)),
                            vld1_u8(LUT_EXPAND[k as usize].as_ptr()),
                        ));
                        (
                            vcvtq_f32_u32(vmovl_u16(vget_low_u16(t))),
                            vcvtq_f32_u32(vmovl_high_u16(t)),
                        )
                    };
                    if (k & 15) != 0 {
                        accum4_neon(scores.add(s), knorm.add(s), vw, t0, k & 15);
                    }
                    if (k >> 4) != 0 {
                        accum4_neon(scores.add(s + 4), knorm.add(s + 4), vw, t1, k >> 4);
                    }
                }
                r += k.count_ones() as usize;
                nz &= nz - 1;
            }
        }
    }
    r as c_int
}

#[inline(never)]
unsafe extern "C" fn prune_gt_neon(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
    thr: f32,
) -> c_int {
    static WEIGHT: [u8; 8] = [1, 2, 4, 8, 16, 32, 64, 128];
    let mut n = 0i32;
    // SAFETY: NEON baseline; caller guarantees valid buffers.
    unsafe {
        let th = vdupq_n_f32(thr);
        let wt = vld1_u8(WEIGHT.as_ptr());
        for p in 0..(npages.max(0) as usize) {
            let mut nz = bytes_nz_neon(cand.add(p * SIFT_OFFMASK_WORDS));
            while nz != 0 {
                let s = p * SIFT_KERN_SLOTS + (nz.trailing_zeros() as usize) * 8;
                let k = ((*cand.add(s >> 6) >> (s & 63)) & 0xFF) as u32;
                let m0 = vcgtq_f32(vld1q_f32(scores.add(s)), th);
                let m1 = vcgtq_f32(vld1q_f32(scores.add(s + 4)), th);
                let bits = u32::from(vaddv_u8(vand_u8(
                    vmovn_u16(vuzp1q_u16(
                        vreinterpretq_u16_u32(m0),
                        vreinterpretq_u16_u32(m1),
                    )),
                    wt,
                )));
                let g = bits & k;
                *cand.add(s >> 6) ^= u64::from(k ^ g) << (s & 63);
                n += g.count_ones() as i32;
                nz &= nz - 1;
            }
        }
    }
    n
}

#[inline(never)]
unsafe extern "C" fn max_merge_neon(
    scores: *mut f32,
    other: *const f32,
    mask: *const u64,
    npages: c_int,
) {
    // SAFETY: NEON baseline; caller guarantees valid buffers.
    unsafe {
        for p in 0..(npages.max(0) as usize) {
            let mut nz = bytes_nz_neon(mask.add(p * SIFT_OFFMASK_WORDS));
            while nz != 0 {
                let s = p * SIFT_KERN_SLOTS + (nz.trailing_zeros() as usize) * 8;
                let k = ((*mask.add(s >> 6) >> (s & 63)) & 0xFF) as u32;
                let a0 = vld1q_f32(scores.add(s));
                let a1 = vld1q_f32(scores.add(s + 4));
                let b0 = vld1q_f32(other.add(s));
                let b1 = vld1q_f32(other.add(s + 4));
                vst1q_f32(
                    scores.add(s),
                    vbslq_f32(
                        lanes4_neon(k & 15),
                        vbslq_f32(vcgtq_f32(a0, b0), a0, b0),
                        a0,
                    ),
                );
                vst1q_f32(
                    scores.add(s + 4),
                    vbslq_f32(
                        lanes4_neon(k >> 4),
                        vbslq_f32(vcgtq_f32(a1, b1), a1, b1),
                        a1,
                    ),
                );
                nz &= nz - 1;
            }
        }
    }
}

#[inline(never)]
unsafe extern "C" fn knorm_neon(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
    // SAFETY: NEON baseline; caller guarantees valid pointers.
    unsafe {
        let b = &*bm;
        let c0 = vdupq_n_f32(b.c0);
        let c1 = vdupq_n_f32(b.c1);
        bm25_for_each_knorm_byte!(
            knorm,
            dl,
            mask,
            npages,
            bytes_nz_neon,
            |kp, row, s, k, last| {
                let d = if s + 7 <= last {
                    vld1q_u16(row.add(s))
                } else {
                    let mut tmp = [0u16; 8];
                    let mut m = k;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        tmp[bit] = *row.add(s + bit);
                        m &= m - 1;
                    }
                    vld1q_u16(tmp.as_ptr())
                };
                vst1q_f32(
                    kp.add(s),
                    vbslq_f32(
                        lanes4_neon(k & 15),
                        vaddq_f32(c0, vmulq_f32(c1, vcvtq_f32_u32(vmovl_u16(vget_low_u16(d))))),
                        vld1q_f32(kp.add(s)),
                    ),
                );
                vst1q_f32(
                    kp.add(s + 4),
                    vbslq_f32(
                        lanes4_neon(k >> 4),
                        vaddq_f32(c0, vmulq_f32(c1, vcvtq_f32_u32(vmovl_high_u16(d)))),
                        vld1q_f32(kp.add(s + 4)),
                    ),
                );
            }
        );
    }
}

#[inline(never)]
unsafe extern "C" fn ub_accum_neon(ub: *mut f32, bounds: *const u8, w: f32, n: c_int) {
    // SAFETY: NEON baseline on AArch64.
    unsafe {
        let vw = vdupq_n_f32(w);
        bm25_ub_accum_loop!(ub, bounds, w, n, 4, |u: *mut f32, bp: *const u8| {
            let b = [
                f32::from(*bp),
                f32::from(*bp.add(1)),
                f32::from(*bp.add(2)),
                f32::from(*bp.add(3)),
            ];
            vst1q_f32(
                u,
                vaddq_f32(vld1q_f32(u), vmulq_f32(vw, vld1q_f32(b.as_ptr()))),
            );
        });
    }
}

pub(crate) const BM25_TABLE_NEON: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_scalar_rs,
    knorm: knorm_neon,
    bm25_accum: bm25_accum_neon,
    bm25_sel: bm25_sel_scalar_rs,
    prune_gt: prune_gt_neon,
    max_merge: max_merge_neon,
    ub_accum: ub_accum_neon,
    select_gt: select_gt_scalar_rs,
    vm_allvisible: vm_scalar_rs,
    attr_mask: attr_mask_scalar_rs,
};
