#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::bm25::simd::{
    SiftGrp, SiftKernels, and_wide_gen, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline,
    grp_andnot_inline, grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, or_wide_gen,
};
use sift_pg_base::guard::opt_slice;

crate::bm25_ffi_slots! {
    #[target_feature(enable = "neon")]
    popcount = bm25_popcount_neon => sift_simd::bits::bits_count_bytes_neon;
    vop = bm25_vop_neon => [
        sift_simd::bits::bits_and_neon, sift_simd::bits::bits_or_neon, sift_simd::bits::bits_andnot_neon,
        sift_simd::bits::bits_and_assign_neon, sift_simd::bits::bits_or_assign_neon,
        sift_simd::bits::bits_andnot_assign_neon
    ];
    tids_below = bm25_tids_below_neon => sift_simd::bm25::tids_below_neon;
    om_scan = bm25_om_scan_neon => sift_simd::bm25::om_scan_scalar;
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
    unsafe { grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| or_wide_gen(d, x, wx, y, wy, w)) };
}
#[inline(never)]
unsafe extern "C" fn bm25_andnot_neon(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe { grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w)) };
}
#[inline(never)]
unsafe extern "C" fn bm25_and_count_neon(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count_inline(&*a, &*b) }
}
#[inline(never)]
unsafe extern "C" fn bm25_count_mask_neon(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe { grp_count_mask_inline(&*g, m, |p, n| sift_simd::bits::bits_count_bytes_neon(opt_slice(p, n))) }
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
unsafe extern "C" fn bm25_ef_rank_neon(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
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
