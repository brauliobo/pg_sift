use crate::bm25::simd::{
    BmwMinMaxOut, EfPackInput, GrpScanOut, PostwOut, SIFT_GROUP_PAGES, SIFT_GROUP_SHIFT,
    SIFT_LIST_BLOCK, SIFT_VEC_PRED_AND, SIFT_VEC_PRED_OR, nbits64, st8,
};
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline(always)]
pub(crate) unsafe fn max_off_tail(t: *const u64, i: u32, n: u32, mut m: u32) -> u32 {
    let slice = unsafe { opt_slice(t, n as usize) };
    for &v in slice.get(i as usize..).unwrap_or(&[]) {
        let o = (v & 0xFFFF) as u32;
        if o > m {
            m = o;
        }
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
    unsafe {
        let slice = opt_slice(t, n as usize);
        for (offset, &v) in slice.get(j as usize..).unwrap_or(&[]).iter().enumerate() {
            let idx = j + offset as u32;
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
            j = idx + 1;
        }
        *out.cnt = j;
        *out.npages = np;
        *out.maxoff = mo;
    }
}
#[inline(always)]
unsafe fn ef_flush_lows(lo_buf: &[u64; SIFT_LIST_BLOCK], cnt: u32, l: u32, lows: *mut u8) {
    unsafe {
        let (mut acc, mut nb, mut p) = (0u64, 0u32, lows);
        for &v in lo_buf.iter().take(cnt as usize) {
            if nb + l >= 64 {
                acc |= v << nb;
                st8(p, acc);
                p = p.add(8);
                acc = v >> (64 - nb);
                nb = nb + l - 64;
            } else {
                acc |= v << nb;
                nb += l;
            }
        }
        while nb >= 8 {
            *p = acc as u8;
            p = p.add(1);
            acc >>= 8;
            nb -= 8;
        }
        if nb != 0 {
            *p = acc as u8;
        }
    }
}
#[inline(always)]
pub(crate) fn ef_pack_tail(
    args: &EfPackInput,
    k: u32,
    lo_buf: &mut [u64; SIFT_LIST_BLOCK],
    hi_buf: &mut [u64; SIFT_LIST_BLOCK],
) {
    unsafe {
        let mask = (1u64 << args.l) - 1;
        let t_slice = opt_slice(args.t, args.cnt as usize);
        for (offset, &tk) in t_slice.get(k as usize..).unwrap_or(&[]).iter().enumerate() {
            let idx = k + offset as u32;
            let blk = (tk >> 16) as u32;
            let off = (tk & 0xFFFF) as u32;
            let v = ((u64::from(blk) << args.ob) | u64::from(off - 1)).wrapping_sub(args.x0);
            lo_buf[idx as usize] = v & mask;
            hi_buf[idx as usize] = (v >> args.l) + u64::from(idx);
        }
        if args.l != 0 {
            ef_flush_lows(lo_buf, args.cnt, args.l, args.lows);
        }
        for &h in hi_buf.iter().take(args.cnt as usize) {
            *args.highs.add((h >> 3) as usize) |= 1u8 << (h & 7);
        }
    }
}
#[inline(always)]
pub(crate) unsafe fn om_scan_tail(
    om: *const u64,
    k: u32,
    nwords: u32,
    (mut c, mut hi): (u32, u32),
    count: *mut u32,
    maxbit: *mut u32,
) {
    unsafe {
        let om_slice = opt_slice(om, nwords as usize);
        for (offset, &w) in om_slice.get(k as usize..).unwrap_or(&[]).iter().enumerate() {
            let idx = k + offset as u32;
            if w != 0 {
                let top = (idx & 7) * 64 + nbits64(w);
                c += w.count_ones();
                if top > hi {
                    hi = top;
                }
            }
        }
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
    unsafe {
        let bound_s = opt_slice(bound, n as usize);
        let tf_s = opt_slice(tf, n as usize);
        for (&b, &t) in bound_s
            .get(i as usize..)
            .unwrap_or(&[])
            .iter()
            .zip(tf_s.get(i as usize..).unwrap_or(&[]))
        {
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
    unsafe {
        let tf_s = opt_slice(tf, n as usize);
        for &v in tf_s.get(i_tf as usize..).unwrap_or(&[]) {
            if v > mtf {
                mtf = v;
            }
        }
        *out.max_tf = mtf;
        if dl_unknown != 0 {
            *out.min_dl = 0;
            return;
        }
        let dl_s = opt_slice(dl, n as usize);
        for &v in dl_s.get(i_dl as usize..).unwrap_or(&[]) {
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
    unsafe {
        let out = opt_slice_mut(o, n);
        let sa = opt_slice(a, n);
        let sb = opt_slice(b, n);
        let iter = out
            .get_mut(start..)
            .unwrap_or(&mut [])
            .iter_mut()
            .zip(sa.get(start..).unwrap_or(&[]))
            .zip(sb.get(start..).unwrap_or(&[]));
        match op {
            SIFT_VEC_PRED_AND => {
                for ((dst, &av), &bv) in iter {
                    *dst = av & bv;
                }
            }
            SIFT_VEC_PRED_OR => {
                for ((dst, &av), &bv) in iter {
                    *dst = av | bv;
                }
            }
            _ => {
                for ((dst, &av), &bv) in iter {
                    *dst = av & !bv;
                }
            }
        }
    }
}
