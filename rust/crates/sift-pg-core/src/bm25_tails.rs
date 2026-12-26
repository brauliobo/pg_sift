//! Shared scalar tail helpers for BM25 bitmap SIMD kernels.

use core::ffi::c_int;

use crate::bm25_simd::{
    BmwMinMaxOut, EfPackArgs, GrpScanOut, PostwOut, SIFT_GROUP_PAGES, SIFT_GROUP_SHIFT,
    SIFT_LIST_BLOCK, SIFT_VOP_AND, SIFT_VOP_OR, nbits64, st8,
};

#[inline(always)]
pub(crate) unsafe fn max_off_tail(t: *const u64, mut i: u32, n: u32, mut m: u32) -> u32 {
    while i < n {
        // SAFETY: `i < n` within `t`.
        let o = (unsafe { *t.add(i as usize) } & 0xFFFF) as u32;
        if o > m {
            m = o;
        }
        i += 1;
    }
    m
}

#[inline(always)]
pub(crate) unsafe fn grp_scan_tail(
    t: *const u64,
    mut j: u32,
    n: u32,
    gid: u32,
    (mut np, mut mo, mut last): (u32, u32, u32),
    out: GrpScanOut,
) {
    while j < n {
        // SAFETY: `j < n` within `t`.
        let v = unsafe { *t.add(j as usize) };
        if ((v >> (16 + SIFT_GROUP_SHIFT)) as u32) != gid {
            break;
        }
        let pg = ((v >> 16) as u32) & (SIFT_GROUP_PAGES as u32 - 1);
        let o = (v & 0xFFFF) as u32;
        if pg != last {
            np += 1;
            last = pg;
        }
        if o > mo {
            mo = o;
        }
        j += 1;
    }
    // SAFETY: caller guarantees valid writable output pointers.
    unsafe {
        *out.cnt = j;
        *out.npages = np;
        *out.maxoff = mo;
    }
}

#[inline(always)]
unsafe fn ef_flush_lows(lo_buf: &[u64; SIFT_LIST_BLOCK], cnt: u32, l: u32, lows: *mut u8) {
    let (mut acc, mut nb, mut p) = (0u64, 0u32, lows);
    for &v in lo_buf.iter().take(cnt as usize) {
        if nb + l >= 64 {
            acc |= v << nb;
            // SAFETY: caller guarantees `lows` has room for `ceil(cnt * l / 8)` bytes.
            unsafe {
                st8(p, acc);
                p = p.add(8);
            }
            acc = v >> (64 - nb);
            nb = nb + l - 64;
        } else {
            acc |= v << nb;
            nb += l;
        }
    }
    while nb >= 8 {
        // SAFETY: within `lows` byte capacity.
        unsafe {
            *p = acc as u8;
            p = p.add(1);
        }
        acc >>= 8;
        nb -= 8;
    }
    if nb != 0 {
        // SAFETY: within `lows` byte capacity.
        unsafe { *p = acc as u8 };
    }
}

#[inline(always)]
pub(crate) unsafe fn ef_pack_tail(
    args: &EfPackArgs,
    mut k: u32,
    lo_buf: &mut [u64; SIFT_LIST_BLOCK],
    hi_buf: &mut [u64; SIFT_LIST_BLOCK],
) {
    let mask = (1u64 << args.l) - 1;
    while k < args.cnt {
        // SAFETY: `k < args.cnt` within `args.t`.
        let tk = unsafe { *args.t.add(k as usize) };
        let blk = (tk >> 16) as u32;
        let off = (tk & 0xFFFF) as u32;
        let v = ((u64::from(blk) << args.ob) | u64::from(off - 1)).wrapping_sub(args.x0);
        lo_buf[k as usize] = v & mask;
        hi_buf[k as usize] = (v >> args.l) + u64::from(k);
        k += 1;
    }
    if args.l != 0 {
        // SAFETY: caller guarantees `args.lows` capacity.
        unsafe { ef_flush_lows(lo_buf, args.cnt, args.l, args.lows) };
    }
    for &h in hi_buf.iter().take(args.cnt as usize) {
        // SAFETY: caller guarantees `args.highs` has room for all high bits.
        unsafe { *args.highs.add((h >> 3) as usize) |= 1u8 << (h & 7) };
    }
}

#[inline(always)]
pub(crate) unsafe fn om_scan_tail(
    om: *const u64,
    mut k: u32,
    nwords: u32,
    (mut c, mut hi): (u32, u32),
    count: *mut u32,
    maxbit: *mut u32,
) {
    while k < nwords {
        // SAFETY: `k < nwords` within `om`.
        let w = unsafe { *om.add(k as usize) };
        if w != 0 {
            let top = (k & 7) * 64 + nbits64(w);
            c += w.count_ones();
            if top > hi {
                hi = top;
            }
        }
        k += 1;
    }
    // SAFETY: caller guarantees valid writable output pointers.
    unsafe {
        *count = c;
        *maxbit = hi;
    }
}

#[inline(always)]
pub(crate) unsafe fn finish_postw_stats(
    bound: *const u8,
    tf: *const u8,
    i: u32,
    n: u32,
    (mut mb, mut nb, mut ne): (u8, u32, u32),
    out: PostwOut,
) {
    // SAFETY: caller guarantees `bound[i..n]`, `tf[i..n]`, and writable outputs.
    unsafe {
        for idx in i as usize..n as usize {
            let b = *bound.add(idx);
            let t = *tf.add(idx);
            if b > mb {
                mb = b;
            }
            nb += u32::from(t > 1);
            ne += u32::from(t >= 17);
        }
        *out.max_bound = mb;
        *out.nnib += nb;
        *out.nesc += ne;
    }
}

#[inline(always)]
pub(crate) unsafe fn bmw_minmax_tail(
    tf: *const u8,
    dl: *const u16,
    (i_tf, i_dl, n): (u32, u32, u32),
    dl_unknown: c_int,
    (mut mtf, mut mdl): (u8, u16),
    out: BmwMinMaxOut,
) {
    // SAFETY: caller guarantees `tf[..n]`, `dl[..n]` (when `dl_unknown == 0`), and writable outputs.
    unsafe {
        for i in i_tf as usize..n as usize {
            let v = *tf.add(i);
            if v > mtf {
                mtf = v;
            }
        }
        *out.max_tf = mtf;
        if dl_unknown != 0 {
            *out.min_dl = 0;
            return;
        }
        for i in i_dl as usize..n as usize {
            let v = *dl.add(i);
            if v < mdl {
                mdl = v;
            }
        }
        *out.min_dl = mdl;
    }
}

#[inline(always)]
pub(crate) unsafe fn vop_tail_inline(
    o: *mut u64,
    a: *const u64,
    b: *const u64,
    start: usize,
    n: usize,
    op: c_int,
) {
    // SAFETY: caller guarantees `o, a, b` cover `n` u64s (raw pointers allow aliasing).
    unsafe {
        match op {
            SIFT_VOP_AND => {
                for i in start..n {
                    *o.add(i) = *a.add(i) & *b.add(i);
                }
            }
            SIFT_VOP_OR => {
                for i in start..n {
                    *o.add(i) = *a.add(i) | *b.add(i);
                }
            }
            _ => {
                for i in start..n {
                    *o.add(i) = *a.add(i) & !*b.add(i);
                }
            }
        }
    }
}
