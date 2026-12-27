//! Baseline scalar fallback table for BM25 bitmap kernels (`sift_kern_scalar`).

use core::ffi::c_int;

use crate::bm25::simd::BmwMinMaxOut;
use crate::bm25::simd::EfPackArgs;
use crate::bm25::simd::GrpScanOut;
use crate::bm25::simd::PostwOut;
use crate::bm25::simd::SIFT_LIST_BLOCK;
use crate::bm25::simd::SiftGrp;
use crate::bm25::simd::SiftKernels;
use crate::bm25::simd::andnot_wide_gen;
use crate::bm25::simd::bmw_minmax_tail;
use crate::bm25::simd::ef_pack_tail;
use crate::bm25::simd::ef_rank_inline;
use crate::bm25::simd::finish_postw_stats;
use crate::bm25::simd::grp_and_count_inline;
use crate::bm25::simd::grp_and2_inline;
use crate::bm25::simd::grp_andnot_inline;
use crate::bm25::simd::grp_count_mask_inline;
use crate::bm25::simd::grp_or2_inline;
use crate::bm25::simd::grp_ranks_inline;
use crate::bm25::simd::grp_scan_tail;
use crate::bm25::simd::grp_tids_inline;
use crate::bm25::simd::max_off_tail;
use crate::bm25::simd::om_scan_tail;
use crate::bm25::simd::or_wide_gen;
use crate::bm25::simd::popcount_words_inline;
use crate::bm25::simd::vop_tail_inline;

unsafe extern "C" fn popcount_sc(p: *const u8, n: usize) -> u64 {
    // SAFETY: caller guarantees `p[..n]`.
    unsafe { popcount_words_inline(p, n) }
}

unsafe extern "C" fn and2_sc(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe {
        grp_and2_inline(a, b, m, o, buf, |d, x, y, w| {
            let mut acc = 0u64;
            let mut q = 0u32;
            while q < w {
                let v = crate::bm25::simd::ld8(x.add(q as usize))
                    & crate::bm25::simd::ld8(y.add(q as usize));
                crate::bm25::simd::st8(d.add(q as usize), v);
                acc |= v;
                q += 8;
            }
            acc != 0
        });
    }
}

unsafe extern "C" fn or2_sc(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe {
        grp_or2_inline(a, b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}

unsafe extern "C" fn andnot_sc(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe {
        grp_andnot_inline(a, b, o, buf, |d, x, y, wy, w| {
            andnot_wide_gen(d, x, y, wy, w)
        });
    }
}

unsafe extern "C" fn and_count_sc(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: caller guarantees valid groups.
    unsafe { grp_and_count_inline(a, b) }
}

unsafe extern "C" fn count_mask_sc(g: *const SiftGrp, m: *const u64) -> u64 {
    // SAFETY: caller guarantees valid group and optional mask.
    unsafe { grp_count_mask_inline(g, m, |p, n| popcount_words_inline(p, n)) }
}

unsafe extern "C" fn tids_sc(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    // SAFETY: caller guarantees valid group, optional mask, and output buffer.
    unsafe { grp_tids_inline(g, m, out) }
}

unsafe extern "C" fn ranks_sc(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    // SAFETY: caller guarantees valid groups and rank buffer.
    unsafe { grp_ranks_inline(src, sub, rank) }
}

unsafe extern "C" fn vop_sc(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    // SAFETY: caller guarantees `o, a, b` cover `n` words.
    unsafe { vop_tail_inline(o, a, b, 0, n, op) };
}

unsafe extern "C" fn ef_rank_sc(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    // SAFETY: caller guarantees `highs..end` and writable `pos`.
    unsafe { ef_rank_inline(highs, end, h, pos) }
}

unsafe extern "C" fn tids_below_sc(t: *const u64, n: u32, lim: u64) -> u32 {
    let mut c = 0u32;
    for j in 0..n as usize {
        // SAFETY: `j < n`.
        c += u32::from(unsafe { *t.add(j) } < lim);
    }
    c
}

unsafe extern "C" fn max_off_sc(t: *const u64, n: u32) -> u32 {
    // SAFETY: caller guarantees `t[..n]`.
    unsafe { max_off_tail(t, 0, n, 1) }
}

unsafe extern "C" fn grp_scan_sc(
    t: *const u64,
    n: u32,
    gid: u32,
    cnt: *mut u32,
    npages: *mut u32,
    maxoff: *mut u32,
) {
    // SAFETY: caller guarantees `t[..n]` and writable outputs.
    unsafe {
        grp_scan_tail(
            t,
            0,
            n,
            gid,
            (0, 0, u32::MAX),
            GrpScanOut {
                cnt,
                npages,
                maxoff,
            },
        );
    }
}

unsafe extern "C" fn ef_pack_sc(
    t: *const u64,
    cnt: u32,
    ob: u32,
    x0: u64,
    l: u32,
    lows: *mut u8,
    highs: *mut u8,
) {
    let mut lo_buf = [0u64; SIFT_LIST_BLOCK];
    let mut hi_buf = [0u64; SIFT_LIST_BLOCK];
    let args = EfPackArgs {
        t,
        cnt,
        ob,
        x0,
        l,
        lows,
        highs,
    };
    ef_pack_tail(&args, 0, &mut lo_buf, &mut hi_buf);
}

unsafe extern "C" fn om_scan_sc(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32) {
    // SAFETY: caller guarantees `om[..nwords]` and writable outputs.
    unsafe { om_scan_tail(om, 0, nwords, (0, 1), count, maxbit) };
}

unsafe extern "C" fn postw_stats_sc(
    bound: *const u8,
    tf: *const u8,
    n: u32,
    max_bound: *mut u8,
    nnib: *mut u32,
    nesc: *mut u32,
) {
    // SAFETY: caller guarantees `bound[..n]`, `tf[..n]`, and writable outputs.
    unsafe {
        let mb = *max_bound;
        finish_postw_stats(
            bound,
            tf,
            0,
            n,
            (mb, 0, 0),
            PostwOut {
                max_bound,
                nnib,
                nesc,
            },
        );
    }
}

unsafe extern "C" fn bmw_minmax_sc(
    tf: *const u8,
    dl: *const u16,
    n: u32,
    dl_unknown: c_int,
    max_tf: *mut u8,
    min_dl: *mut u16,
) {
    // SAFETY: caller guarantees `tf[..n]`, optional `dl[..n]`, and writable outputs.
    unsafe {
        bmw_minmax_tail(
            tf,
            dl,
            (0, 0, n),
            dl_unknown,
            (0, u16::MAX),
            BmwMinMaxOut { max_tf, min_dl },
        );
    }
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
    max_off: max_off_sc,
    grp_scan: grp_scan_sc,
    ef_pack: ef_pack_sc,
    om_scan: om_scan_sc,
    postw_stats: postw_stats_sc,
    bmw_minmax: bmw_minmax_sc,
};
