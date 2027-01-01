#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use super::bm25_kern::{
    SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftBm25, SiftBm25Kernels, attr_mask_scalar_rs, bm25_sel_scalar_rs,
    bm25_simd_io, expand_scalar_rs, for_each_knorm_byte, max_merge_slices, prune_gt_slices, select_gt_scalar_rs,
    tf_decode_scalar_rs, ub_accum_slot,
};
use crate::seg_abi::OffsetMask;
use core::arch::aarch64::*;
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

bm25_simd_io! {
    load "neon" load_u8x8([u8; 8]) -> uint8x8_t = vld1_u8;
    load "neon" load_u8([u8; 16]) -> uint8x16_t = vld1q_u8;
    load "neon" load_u16([u16; 8]) -> uint16x8_t = vld1q_u16;
    load "neon" load_u32([u32; 4]) -> uint32x4_t = vld1q_u32;
    load "neon" load_u64([u64; 2]) -> uint64x2_t = vld1q_u64;
    load "neon" load_f32([f32; 4]) -> float32x4_t = vld1q_f32;
    store "neon" store_f32([f32; 4], float32x4_t) = vst1q_f32;
}
#[inline]
#[target_feature(enable = "neon")]
fn neon_movemask64(v0: uint8x16_t, v1: uint8x16_t, v2: uint8x16_t, v3: uint8x16_t) -> u64 {
    const BYTE_BITS: [u8; 16] = [1, 2, 4, 8, 16, 32, 64, 128, 1, 2, 4, 8, 16, 32, 64, 128];
    let b = load_u8(&BYTE_BITS);
    let p0 = vpaddq_u8(vandq_u8(v0, b), vandq_u8(v1, b));
    let p1 = vpaddq_u8(vandq_u8(v2, b), vandq_u8(v3, b));
    let q = vpaddq_u8(p0, p1);
    vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(q, q)))
}
#[inline]
#[target_feature(enable = "neon")]
fn bytes_nz_neon(pm: &OffsetMask) -> u64 {
    let q = pm.as_chunks::<2>().0;
    !neon_movemask64(
        vceqzq_u8(vreinterpretq_u8_u64(load_u64(&q[0]))),
        vceqzq_u8(vreinterpretq_u8_u64(load_u64(&q[1]))),
        vceqzq_u8(vreinterpretq_u8_u64(load_u64(&q[2]))),
        vceqzq_u8(vreinterpretq_u8_u64(load_u64(&q[3]))),
    )
}
#[inline]
#[target_feature(enable = "neon")]
fn lanes4_neon(k: u32) -> uint32x4_t {
    const LANE_BITS: [u32; 4] = [1, 2, 4, 8];
    vtstq_u32(vdupq_n_u32(k), load_u32(&LANE_BITS))
}
#[inline(never)]
#[target_feature(enable = "neon")]
unsafe extern "C" fn prune_gt_neon(cand: *mut u64, scores: *const f32, npages: c_int, thr: f32) -> c_int {
    const WEIGHT: [u8; 8] = [1, 2, 4, 8, 16, 32, 64, 128];
    let np = npages.max(0) as usize;
    let (c_pages, sc_pages) = unsafe {
        prune_gt_slices(opt_slice_mut(cand, np * SIFT_OFFMASK_WORDS), opt_slice(scores, np * SIFT_KERN_SLOTS))
    };
    let (th, wt, mut n) = (vdupq_n_f32(thr), load_u8x8(&WEIGHT), 0i32);
    for (c_pg, sc_pg) in c_pages.iter_mut().zip(sc_pages) {
        let sc_b = sc_pg.as_chunks::<8>().0;
        let mut nz = bytes_nz_neon(c_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let sh = (b * 8) & 63;
            let k = ((c_pg[b >> 3] >> sh) & 0xFF) as u32;
            let sc4 = sc_b[b].as_chunks::<4>().0;
            let m0 = vcgtq_f32(load_f32(&sc4[0]), th);
            let m1 = vcgtq_f32(load_f32(&sc4[1]), th);
            let bits = u32::from(vaddv_u8(vand_u8(
                vmovn_u16(vuzp1q_u16(vreinterpretq_u16_u32(m0), vreinterpretq_u16_u32(m1))),
                wt,
            )));
            let g = bits & k;
            c_pg[b >> 3] ^= u64::from(k ^ g) << sh;
            n += g.count_ones() as i32;
            nz &= nz - 1;
        }
    }
    n
}
#[inline(never)]
#[target_feature(enable = "neon")]
unsafe extern "C" fn max_merge_neon(scores: *mut f32, other: *const f32, mask: *const u64, npages: c_int) {
    let np = npages.max(0) as usize;
    let (sc_pages, oth_pages, m_pages) = unsafe {
        max_merge_slices(
            opt_slice_mut(scores, np * SIFT_KERN_SLOTS),
            opt_slice(other, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
        )
    };
    for ((sc_pg, oth_pg), m_pg) in sc_pages.iter_mut().zip(oth_pages).zip(m_pages) {
        let (sc_b, oth_b) = (sc_pg.as_chunks_mut::<8>().0, oth_pg.as_chunks::<8>().0);
        let mut nz = bytes_nz_neon(m_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let k = ((m_pg[b >> 3] >> ((b * 8) & 63)) & 0xFF) as u32;
            let (sc4, oth4) = (sc_b[b].as_chunks_mut::<4>().0, oth_b[b].as_chunks::<4>().0);
            let (a0, a1, b0, b1) = (load_f32(&sc4[0]), load_f32(&sc4[1]), load_f32(&oth4[0]), load_f32(&oth4[1]));
            store_f32(&mut sc4[0], vbslq_f32(lanes4_neon(k & 15), vbslq_f32(vcgtq_f32(a0, b0), a0, b0), a0));
            store_f32(&mut sc4[1], vbslq_f32(lanes4_neon(k >> 4), vbslq_f32(vcgtq_f32(a1, b1), a1, b1), a1));
            nz &= nz - 1;
        }
    }
}
#[inline(never)]
#[target_feature(enable = "neon")]
unsafe extern "C" fn knorm_neon(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
    unsafe {
        let np = npages.max(0) as usize;
        let rows = opt_slice(dl, np);
        for_each_knorm_byte(
            opt_slice_mut(knorm, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
            &*bm,
            |page, len| opt_slice(rows[page], len),
            |pm| bytes_nz_neon(pm),
            |kp, row, s, k, c0, c1| {
                let (vc0, vc1) = (vdupq_n_f32(c0), vdupq_n_f32(c1));
                let d = if let Some(chunk) = row.get(s..s + 8).and_then(|sl| sl.first_chunk::<8>()) {
                    load_u16(chunk)
                } else {
                    let mut tmp = [0u16; 8];
                    let mut m = k;
                    while m != 0 {
                        let bit = m.trailing_zeros() as usize;
                        tmp[bit] = row[s + bit];
                        m &= m - 1;
                    }
                    load_u16(&tmp)
                };
                let kp4 = kp.as_chunks_mut::<4>().0;
                let lo = vaddq_f32(vc0, vmulq_f32(vc1, vcvtq_f32_u32(vmovl_u16(vget_low_u16(d)))));
                let hi = vaddq_f32(vc0, vmulq_f32(vc1, vcvtq_f32_u32(vmovl_high_u16(d))));
                let (cur0, cur1) = (load_f32(&kp4[0]), load_f32(&kp4[1]));
                store_f32(&mut kp4[0], vbslq_f32(lanes4_neon(k & 15), lo, cur0));
                store_f32(&mut kp4[1], vbslq_f32(lanes4_neon(k >> 4), hi, cur1));
            },
        );
    }
}
ub_accum_slot!(
    #[target_feature(enable = "neon")]
    ub_accum_neon = sift_simd::bm25::ub_accum_neon
);
pub(crate) const BM25_TABLE_NEON: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_scalar_rs,
    knorm: knorm_neon,
    bm25_sel: bm25_sel_scalar_rs,
    prune_gt: prune_gt_neon,
    max_merge: max_merge_neon,
    ub_accum: ub_accum_neon,
    select_gt: select_gt_scalar_rs,
    attr_mask: attr_mask_scalar_rs,
};
