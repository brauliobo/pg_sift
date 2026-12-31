#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::bm25::simd::{
    SiftGrp, SiftKernels, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline, grp_andnot_inline,
    grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, or_wide_gen,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

crate::bm25_ffi_slots! {
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    popcount = bm25_popcount_avx2 => sift_simd::bits::bits_count_bytes_avx2;
    vop = bm25_vop_avx2 => [
        sift_simd::bits::bits_and_avx2, sift_simd::bits::bits_or_avx2, sift_simd::bits::bits_andnot_avx2,
        sift_simd::bits::bits_and_assign_avx2, sift_simd::bits::bits_or_assign_avx2,
        sift_simd::bits::bits_andnot_assign_avx2
    ];
    tids_below = bm25_tids_below_avx2 => sift_simd::bm25::tids_below_avx2;
    om_scan = bm25_om_scan_avx2 => sift_simd::bm25::om_scan_avx2;
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and2_avx2(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    unsafe {
        grp_and2_inline(&*a, &*b, m, o, buf, |d, x, y, w| {
            sift_simd::bm25::and_wide_avx2(
                opt_slice_mut(d, w as usize),
                opt_slice(x, w as usize),
                opt_slice(y, w as usize),
            )
        });
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_or2_avx2(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe { grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| or_wide_gen(d, x, wx, y, wy, w)) };
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_andnot_avx2(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe { grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w)) };
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and_count_avx2(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count_inline(&*a, &*b) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_count_mask_avx2(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe { grp_count_mask_inline(&*g, m, |p, n| sift_simd::bits::bits_count_bytes_avx2(opt_slice(p, n))) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_tids_avx2(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids_inline(&*g, m, out) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ranks_avx2(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { grp_ranks_inline(&*src, &*sub, rank) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ef_rank_avx2(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
}
pub const AVX2_TABLE: SiftKernels = SiftKernels {
    popcount: bm25_popcount_avx2,
    and2: bm25_and2_avx2,
    or2: bm25_or2_avx2,
    andnot: bm25_andnot_avx2,
    and_count: bm25_and_count_avx2,
    count_mask: bm25_count_mask_avx2,
    tids: bm25_tids_avx2,
    ranks: bm25_ranks_avx2,
    vop: bm25_vop_avx2,
    ef_rank: bm25_ef_rank_avx2,
    tids_below: bm25_tids_below_avx2,
    om_scan: bm25_om_scan_avx2,
};
