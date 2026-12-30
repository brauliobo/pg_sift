#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::bm25::simd::{
    SiftGrp, SiftKernels, and_wide_gen, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline,
    grp_andnot_inline, grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, om_scan_tail,
    or_wide_gen, popcount_words_inline,
};
use core::arch::aarch64::*;
use core::ffi::c_int;
#[inline(never)]
unsafe extern "C" fn bm25_popcount_neon(p: *const u8, n: usize) -> u64 {
    unsafe {
        if n < 64 {
            return popcount_words_inline(p, n);
        }
        {
            let mut acc = vdupq_n_u64(0);
            let mut i = 0usize;
            while i + 64 <= n {
                let mut a16 = vdupq_n_u16(0);
                let lim = (i + 64 * 1000).min(n);
                while i + 64 <= lim {
                    let c = vaddq_u8(
                        vaddq_u8(vcntq_u8(vld1q_u8(p.add(i))), vcntq_u8(vld1q_u8(p.add(i + 16)))),
                        vaddq_u8(vcntq_u8(vld1q_u8(p.add(i + 32))), vcntq_u8(vld1q_u8(p.add(i + 48)))),
                    );
                    a16 = vpadalq_u8(a16, c);
                    i += 64;
                }
                acc = vpadalq_u32(acc, vpaddlq_u16(a16));
            }
            vaddvq_u64(acc) + popcount_words_inline(p.add(i), n - i)
        }
    }
}
#[inline(never)]
unsafe extern "C" fn bm25_and2_neon(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    unsafe { grp_and2_inline(&*a, &*b, m, o, buf, |d, x, y, w| and_wide_gen(d, x, y, w)) };
}
#[inline(never)]
unsafe extern "C" fn bm25_or2_neon(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}
#[inline(never)]
unsafe extern "C" fn bm25_andnot_neon(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w));
    }
}
#[inline(never)]
unsafe extern "C" fn bm25_and_count_neon(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count_inline(&*a, &*b) }
}
#[inline(never)]
unsafe extern "C" fn bm25_count_mask_neon(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe { grp_count_mask_inline(&*g, m, |p, n| bm25_popcount_neon(p, n)) }
}
#[inline(never)]
unsafe extern "C" fn bm25_tids_neon(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids_inline(&*g, m, out) }
}
#[inline(never)]
unsafe extern "C" fn bm25_ranks_neon(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { grp_ranks_inline(&*src, &*sub, rank) }
}
#[inline(never)]
unsafe extern "C" fn bm25_vop_neon(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    unsafe {
        crate::bm25_vop_vec_body!(o, a, b, n, op, 2, vld1q_u64, vst1q_u64, vandq_u64, vorrq_u64, |vb, va| vbicq_u64(
            va, vb
        ));
    }
}
#[inline(never)]
unsafe extern "C" fn bm25_ef_rank_neon(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
}
#[inline(never)]
unsafe extern "C" fn bm25_tids_below_neon(t: *const u64, n: u32, lim: u64) -> u32 {
    unsafe {
        let vlim = vdupq_n_u64(lim);
        let mut acc = vdupq_n_u64(0);
        let mut j = 0u32;
        while j + 2 <= n {
            acc = vsubq_u64(acc, vcltq_u64(vld1q_u64(t.add(j as usize)), vlim));
            j += 2;
        }
        let mut c = vaddvq_u64(acc) as u32;
        for j in j..n {
            c += u32::from(*t.add(j as usize) < lim);
        }
        c
    }
}
#[inline(never)]
unsafe extern "C" fn bm25_om_scan_neon(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32) {
    unsafe { om_scan_tail(om, 0, nwords, (0, 1), count, maxbit) };
}
pub const NEON_TABLE: SiftKernels = SiftKernels {
    popcount: bm25_popcount_neon,
    and2: bm25_and2_neon,
    or2: bm25_or2_neon,
    andnot: bm25_andnot_neon,
    and_count: bm25_and_count_neon,
    count_mask: bm25_count_mask_neon,
    tids: bm25_tids_neon,
    ranks: bm25_ranks_neon,
    vop: bm25_vop_neon,
    ef_rank: bm25_ef_rank_neon,
    tids_below: bm25_tids_below_neon,
    om_scan: bm25_om_scan_neon,
};
