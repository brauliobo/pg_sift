use crate::bm25::simd::{
    SiftGrp, SiftKernels, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline, grp_andnot_inline,
    grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, om_scan_tail, or_wide_gen,
    popcount_words_inline, vop_tail_inline,
};
use core::ffi::c_int;
unsafe extern "C" fn popcount_sc(p: *const u8, n: usize) -> u64 {
    unsafe { popcount_words_inline(p, n) }
}
unsafe extern "C" fn and2_sc(a: *const SiftGrp, b: *const SiftGrp, m: *const u64, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_and2_inline(&*a, &*b, m, o, buf, |d, x, y, w| {
            let mut acc = 0u64;
            for q in (0..w).step_by(8) {
                let v = crate::bm25::simd::ld8(x.add(q as usize)) & crate::bm25::simd::ld8(y.add(q as usize));
                crate::bm25::simd::st8(d.add(q as usize), v);
                acc |= v;
            }
            acc != 0
        });
    }
}
unsafe extern "C" fn or2_sc(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}
unsafe extern "C" fn andnot_sc(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w));
    }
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
unsafe extern "C" fn vop_sc(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    unsafe { vop_tail_inline(o, a, b, 0, n, op) };
}
unsafe extern "C" fn ef_rank_sc(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
}
unsafe extern "C" fn tids_below_sc(t: *const u64, n: u32, lim: u64) -> u32 {
    let mut c = 0u32;
    for j in 0..n as usize {
        c += u32::from(unsafe { *t.add(j) } < lim);
    }
    c
}
unsafe extern "C" fn om_scan_sc(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32) {
    unsafe { om_scan_tail(om, 0, nwords, (0, 1), count, maxbit) };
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
