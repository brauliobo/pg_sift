use crate::bm25::simd::{
    SiftGrp, SiftKernels, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline, grp_andnot_inline,
    grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, or_wide_gen, popcount_words_inline,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

crate::bm25_ffi_slots! {
    popcount = popcount_sc => sift_simd::bits::bits_count_bytes_scalar;
    vop = vop_sc => [
        sift_simd::bits::bits_and_scalar, sift_simd::bits::bits_or_scalar, sift_simd::bits::bits_andnot_scalar,
        sift_simd::bits::bits_and_assign_scalar, sift_simd::bits::bits_or_assign_scalar,
        sift_simd::bits::bits_andnot_assign_scalar
    ];
    tids_below = tids_below_sc => sift_simd::bm25::tids_below_scalar;
    om_scan = om_scan_sc => sift_simd::bm25::om_scan_scalar;
}
unsafe extern "C" fn and2_sc(a: *const SiftGrp, b: *const SiftGrp, m: *const u64, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_and2_inline(&*a, &*b, m, o, buf, |d, x, y, w| {
            sift_simd::bm25::and_wide_scalar(
                opt_slice_mut(d, w as usize),
                opt_slice(x, w as usize),
                opt_slice(y, w as usize),
            )
        });
    }
}
unsafe extern "C" fn or2_sc(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe { grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| or_wide_gen(d, x, wx, y, wy, w)) };
}
unsafe extern "C" fn andnot_sc(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe { grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w)) };
}
unsafe extern "C" fn and_count_sc(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count_inline(&*a, &*b) }
}
unsafe extern "C" fn count_mask_sc(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe { grp_count_mask_inline(&*g, m, |p, n| popcount_words_inline(p, n)) }
}
unsafe extern "C" fn tids_sc(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids_inline(&*g, m, out) }
}
unsafe extern "C" fn ranks_sc(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { grp_ranks_inline(&*src, &*sub, rank) }
}
unsafe extern "C" fn ef_rank_sc(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
}
pub const SCALAR_TABLE: SiftKernels = SiftKernels {
    popcount: popcount_sc,
    and2: and2_sc,
    or2: or2_sc,
    andnot: andnot_sc,
    and_count: and_count_sc,
    count_mask: count_mask_sc,
    tids: tids_sc,
    ranks: ranks_sc,
    vop: vop_sc,
    ef_rank: ef_rank_sc,
    tids_below: tids_below_sc,
    om_scan: om_scan_sc,
};
