//! C-ABI FFI exports for BM25 bitmap SIMD kernel tables (`sift_kern_avx2`,
//! `sift_kern_avx512`, `sift_kern_neon`), replacing `src/bm25/bitmap/{avx2.c,avx512.c,neon.c}`.
//!
//! Under `feature = "simd-none"`, all three tables dispatch to pure baseline
//! scalar functions with zero POPCNT/BMI/AVX2/AVX-512 instructions.

use core::ffi::c_int;
use core::ptr;

pub(crate) use crate::bm25_tails::{
    bmw_minmax_tail, ef_pack_tail, finish_postw_stats, grp_scan_tail, max_off_tail, om_scan_tail,
    vop_tail_inline,
};
pub use sift_bm25::bitmap::nbits64;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_GROUP_SHIFT;
pub const SIFT_GROUP_PAGES: u64 = 256;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_LIST_BLOCK;

pub const SIFT_VOP_AND: c_int = 0;
pub const SIFT_VOP_OR: c_int = 1;

/// C-ABI mirror of `sift_grp` in `src/bm25/bitmap/bitmap.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGrp {
    pub gid: u32,
    pub w: u32,
    pub base: u32,
    pub n: u32,
    pub pages: [u64; 4],
    pub off: *const u8,
}

/// C-ABI mirror of `sift_kernels` in `src/bm25/bitmap/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKernels {
    pub popcount: unsafe extern "C" fn(p: *const u8, n: usize) -> u64,
    pub and2: unsafe extern "C" fn(
        a: *const SiftGrp,
        b: *const SiftGrp,
        mask: *const u64,
        o: *mut SiftGrp,
        buf: *mut u8,
    ),
    pub or2:
        unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8),
    pub andnot:
        unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8),
    pub and_count: unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp) -> u64,
    pub count_mask: unsafe extern "C" fn(g: *const SiftGrp, mask: *const u64) -> u64,
    pub tids: unsafe extern "C" fn(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32,
    pub ranks:
        unsafe extern "C" fn(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32,
    pub vop:
        unsafe extern "C" fn(o: *mut u64, a: *const u64, b: *const u64, nwords: usize, op: c_int),
    pub ef_rank:
        unsafe extern "C" fn(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64,
    pub tids_below: unsafe extern "C" fn(t: *const u64, n: u32, lim: u64) -> u32,
    pub max_off: unsafe extern "C" fn(t: *const u64, n: u32) -> u32,
    pub grp_scan: unsafe extern "C" fn(
        t: *const u64,
        n: u32,
        gid: u32,
        cnt: *mut u32,
        npages: *mut u32,
        maxoff: *mut u32,
    ),
    pub ef_pack: unsafe extern "C" fn(
        t: *const u64,
        cnt: u32,
        ob: u32,
        x0: u64,
        l: u32,
        lows: *mut u8,
        highs: *mut u8,
    ),
    pub om_scan:
        unsafe extern "C" fn(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32),
    pub postw_stats: unsafe extern "C" fn(
        bound: *const u8,
        tf: *const u8,
        n: u32,
        max_bound: *mut u8,
        nnib: *mut u32,
        nesc: *mut u32,
    ),
    pub bmw_minmax: unsafe extern "C" fn(
        tf: *const u8,
        dl: *const u16,
        n: u32,
        dl_unknown: c_int,
        max_tf: *mut u8,
        min_dl: *mut u16,
    ),
}

#[derive(Debug)]
pub(crate) struct GrpScanOut {
    pub cnt: *mut u32,
    pub npages: *mut u32,
    pub maxoff: *mut u32,
}

#[cfg(not(feature = "simd-none"))]
impl GrpScanOut {
    #[inline(always)]
    pub const fn new(cnt: *mut u32, npages: *mut u32, maxoff: *mut u32) -> Self {
        Self {
            cnt,
            npages,
            maxoff,
        }
    }
}

#[derive(Debug)]
pub(crate) struct EfPackArgs {
    pub t: *const u64,
    pub cnt: u32,
    pub ob: u32,
    pub x0: u64,
    pub l: u32,
    pub lows: *mut u8,
    pub highs: *mut u8,
}

#[cfg(not(feature = "simd-none"))]
impl EfPackArgs {
    #[inline(always)]
    pub const fn new(
        t: *const u64,
        cnt: u32,
        ob: u32,
        x0: u64,
        l: u32,
        lows: *mut u8,
        highs: *mut u8,
    ) -> Self {
        Self {
            t,
            cnt,
            ob,
            x0,
            l,
            lows,
            highs,
        }
    }
}

#[derive(Debug)]
pub(crate) struct PostwOut {
    pub max_bound: *mut u8,
    pub nnib: *mut u32,
    pub nesc: *mut u32,
}

#[derive(Debug)]
pub(crate) struct BmwMinMaxOut {
    pub max_tf: *mut u8,
    pub min_dl: *mut u16,
}

// ============================================================================
// Shared `#[inline(always)]` bitmap primitives (monomorphized per ISA caller)
// ============================================================================

#[inline(always)]
pub(crate) unsafe fn ld8(p: *const u8) -> u64 {
    // SAFETY: caller guarantees `p` is readable for 8 bytes.
    unsafe { ptr::read_unaligned(p.cast::<u64>()) }
}

#[inline(always)]
pub(crate) unsafe fn st8(p: *mut u8, x: u64) {
    // SAFETY: caller guarantees `p` is writable for 8 bytes.
    unsafe { ptr::write_unaligned(p.cast::<u64>(), x) };
}

#[inline(always)]
pub(crate) unsafe fn ld_upto8(p: *const u8, end: *const u8) -> u64 {
    // SAFETY: caller guarantees `p <= end` in the same allocation.
    let avail = unsafe { end.offset_from(p) };
    if avail >= 8 {
        // SAFETY: `avail >= 8`.
        return unsafe { ld8(p) };
    }
    let mut buf = [0u8; 8];
    if avail > 0 {
        // SAFETY: `0 < avail < 8`, `p` readable for `avail` bytes.
        unsafe { ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), avail as usize) };
    }
    u64::from_le_bytes(buf)
}

#[inline(always)]
pub(crate) unsafe fn ldn(p: *const u8, w: u32) -> u64 {
    // SAFETY: caller guarantees `p` is readable for `w` bytes (`w in {1, 2, 4, 8}`).
    unsafe {
        match w {
            1 => u64::from(*p),
            2 => u64::from(ptr::read_unaligned(p.cast::<u16>())),
            4 => u64::from(ptr::read_unaligned(p.cast::<u32>())),
            _ => ld8(p),
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn stn(p: *mut u8, w: u32, x: u64) {
    // SAFETY: caller guarantees `p` is writable for `w` bytes (`w in {1, 2, 4, 8}`).
    unsafe {
        match w {
            1 => *p = x as u8,
            2 => ptr::write_unaligned(p.cast::<u16>(), x as u16),
            4 => ptr::write_unaligned(p.cast::<u32>(), x as u32),
            _ => st8(p, x),
        }
    }
}

#[inline(always)]
pub(crate) unsafe fn ldq(p: *const u8, w: u32, q: u32) -> u64 {
    if p.is_null() || q >= w {
        0
    } else if w < 8 {
        // SAFETY: `q == 0 < w < 8`, `p` readable for `w` bytes.
        unsafe { ldn(p, w) }
    } else {
        // SAFETY: `q + 8 <= w`, `p.add(q)` readable for 8 bytes.
        unsafe { ld8(p.add(q as usize)) }
    }
}

#[inline(always)]
pub(crate) unsafe fn load_mask4(m: *const u64) -> [u64; 4] {
    if m.is_null() {
        [u64::MAX; 4]
    } else {
        // SAFETY: caller guarantees non-null `m` holds 4 readable u64s.
        unsafe { [*m, *m.add(1), *m.add(2), *m.add(3)] }
    }
}

#[inline(always)]
pub(crate) unsafe fn grp_pair_meta(
    a: *const SiftGrp,
    b: *const SiftGrp,
) -> (u32, u32, u32, [u64; 4], [u64; 4], *const u8, *const u8) {
    // SAFETY: caller guarantees valid `a` and `b`.
    unsafe {
        let ga = &*a;
        let gb = &*b;
        (ga.gid, ga.w, gb.w, ga.pages, gb.pages, ga.off, gb.off)
    }
}

#[inline(always)]
pub(crate) unsafe fn grp_set(o: *mut SiftGrp, gid: u32, w: u32, pages: [u64; 4], off: *const u8) {
    // SAFETY: caller guarantees `o` is valid writable `SiftGrp`.
    unsafe {
        ptr::write(
            o,
            SiftGrp {
                gid,
                w,
                base: 0,
                n: 0,
                pages,
                off,
            },
        );
    }
}

#[inline(always)]
pub(crate) unsafe fn popcount_words_inline(p: *const u8, n: usize) -> u64 {
    let mut c = 0u64;
    let mut i = 0usize;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n`.
        c += u64::from(unsafe { ld8(p.add(i)) }.count_ones());
        i += 8;
    }
    while i < n {
        // SAFETY: `i < n`.
        c += u64::from(unsafe { *p.add(i) }.count_ones());
        i += 1;
    }
    c
}

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(always)]
pub(crate) unsafe fn and_wide_gen(d: *mut u8, a: *const u8, b: *const u8, w: u32) -> bool {
    let mut acc = 0u64;
    let mut q = 0u32;
    while q < w {
        // SAFETY: `w` is a multiple of 8; `d, a, b` cover `w` bytes.
        unsafe {
            let x = ld8(a.add(q as usize)) & ld8(b.add(q as usize));
            st8(d.add(q as usize), x);
            acc |= x;
        }
        q += 8;
    }
    acc != 0
}

#[inline(always)]
pub(crate) unsafe fn or_wide_gen(d: *mut u8, a: *const u8, wa: u32, b: *const u8, wb: u32, w: u32) {
    let mut q = 0u32;
    while q < w {
        // SAFETY: `d` covers `w` bytes; `ldq` bounds-checks `wa`/`wb`.
        unsafe { st8(d.add(q as usize), ldq(a, wa, q) | ldq(b, wb, q)) };
        q += 8;
    }
}

#[inline(always)]
pub(crate) unsafe fn andnot_wide_gen(
    d: *mut u8,
    a: *const u8,
    b: *const u8,
    wb: u32,
    w: u32,
) -> bool {
    let mut acc = 0u64;
    let mut q = 0u32;
    while q < w {
        // SAFETY: `d` and `a` cover `w` bytes; `ldq` bounds-checks `wb`.
        unsafe {
            let x = ld8(a.add(q as usize)) & !ldq(b, wb, q);
            st8(d.add(q as usize), x);
            acc |= x;
        }
        q += 8;
    }
    acc != 0
}

#[inline(always)]
pub(crate) unsafe fn cnt_wide_gen(a: *const u8, b: *const u8, w: u32) -> u64 {
    let mut c = 0u64;
    let mut q = 0u32;
    while q < w {
        // SAFETY: `a` and `b` cover `w` bytes (multiple of 8).
        c += u64::from((unsafe { ld8(a.add(q as usize)) & ld8(b.add(q as usize)) }).count_ones());
        q += 8;
    }
    c
}

#[inline(always)]
pub(crate) unsafe fn grp_and2_inline<F>(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
    mut and_wide: F,
) where
    F: FnMut(*mut u8, *const u8, *const u8, u32) -> bool,
{
    // SAFETY: caller guarantees valid `a`, `b`, and optional 4-word `m`.
    let (gid, wa, wb, a_pages, b_pages, a_off, b_off) = unsafe { grp_pair_meta(a, b) };
    // SAFETY: caller guarantees `m` is null or 4 readable u64s.
    let mask_words = unsafe { load_mask4(m) };
    let w = wa.min(wb);
    let mut pages = [0u64; 4];
    let (mut ra, mut rb, mut k) = (0u32, 0u32, 0u32);
    for j in 0..4usize {
        let (pa, pb) = (a_pages[j], b_pages[j]);
        let mut mm = pa & pb & mask_words[j];
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            let ia = ra + (pa & (bit - 1)).count_ones();
            let ib = rb + (pb & (bit - 1)).count_ones();
            // SAFETY: `ia`/`ib` are valid page indices in `a_off`/`b_off`; `k <= ia`.
            unsafe {
                let xa = a_off.add((ia as usize) * (wa as usize));
                let xb = b_off.add((ib as usize) * (wb as usize));
                let dst = buf.add((k as usize) * (w as usize));
                let keep = if w <= 8 {
                    let x = ldn(xa, w) & ldn(xb, w);
                    if x != 0 {
                        stn(dst, w, x);
                    }
                    x != 0
                } else {
                    and_wide(dst, xa, xb, w)
                };
                if keep {
                    k += 1;
                    pages[j] |= bit;
                }
            }
            mm &= mm - 1;
        }
        ra += pa.count_ones();
        rb += pb.count_ones();
    }
    // SAFETY: `o` is valid writable `SiftGrp`.
    unsafe { grp_set(o, gid, w, pages, buf) };
}

#[inline(always)]
pub(crate) unsafe fn grp_or2_inline<F>(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
    mut or_wide: F,
) where
    F: FnMut(*mut u8, *const u8, u32, *const u8, u32, u32),
{
    // SAFETY: caller guarantees valid `a` and `b`.
    let (gid, wa, wb, a_pages, b_pages, a_off, b_off) = unsafe { grp_pair_meta(a, b) };
    let w = wa.max(wb);
    let mut pages = [0u64; 4];
    let (mut ia, mut ib, mut k) = (0u32, 0u32, 0u32);
    for j in 0..4usize {
        let (pa, pb) = (a_pages[j], b_pages[j]);
        pages[j] = pa | pb;
        let mut mm = pa | pb;
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            // SAFETY: `ia`/`ib`/`k` stay within `a_off`/`b_off`/`buf`.
            unsafe {
                let xa = if (pa & bit) != 0 {
                    let p = a_off.add((ia as usize) * (wa as usize));
                    ia += 1;
                    p
                } else {
                    ptr::null()
                };
                let xb = if (pb & bit) != 0 {
                    let p = b_off.add((ib as usize) * (wb as usize));
                    ib += 1;
                    p
                } else {
                    ptr::null()
                };
                let dst = buf.add((k as usize) * (w as usize));
                if w <= 8 {
                    let va = if xa.is_null() { 0 } else { ldn(xa, wa) };
                    let vb = if xb.is_null() { 0 } else { ldn(xb, wb) };
                    stn(dst, w, va | vb);
                } else {
                    or_wide(dst, xa, wa, xb, wb, w);
                }
            }
            k += 1;
            mm &= mm - 1;
        }
    }
    // SAFETY: `o` is valid writable `SiftGrp`.
    unsafe { grp_set(o, gid, w, pages, buf) };
}

#[inline(always)]
pub(crate) unsafe fn grp_andnot_inline<F>(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
    mut andnot_wide: F,
) where
    F: FnMut(*mut u8, *const u8, *const u8, u32, u32) -> bool,
{
    // SAFETY: caller guarantees valid `a` and `b`.
    let (gid, w, wb, a_pages, b_pages, a_off, b_off) = unsafe { grp_pair_meta(a, b) };
    let wm = w.min(wb);
    let mut pages = [0u64; 4];
    let (mut ia, mut rb, mut k) = (0u32, 0u32, 0u32);
    for j in 0..4usize {
        let (pa, pb) = (a_pages[j], b_pages[j]);
        let mut mm = pa;
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            // SAFETY: `ia`/`rb`/`k` stay within `a_off`/`b_off`/`buf`; `k <= ia`.
            unsafe {
                let xa = a_off.add((ia as usize) * (w as usize));
                let xb = if (pb & bit) != 0 {
                    let ib = rb + (pb & (bit - 1)).count_ones();
                    b_off.add((ib as usize) * (wb as usize))
                } else {
                    ptr::null()
                };
                let dst = buf.add((k as usize) * (w as usize));
                let keep = if w <= 8 {
                    let vb = if xb.is_null() { 0 } else { ldn(xb, wm) };
                    let x = ldn(xa, w) & !vb;
                    if x != 0 {
                        stn(dst, w, x);
                    }
                    x != 0
                } else {
                    andnot_wide(dst, xa, xb, wm, w)
                };
                if keep {
                    k += 1;
                    pages[j] |= bit;
                }
            }
            ia += 1;
            mm &= mm - 1;
        }
        rb += pb.count_ones();
    }
    // SAFETY: `o` is valid writable `SiftGrp`.
    unsafe { grp_set(o, gid, w, pages, buf) };
}

#[inline(always)]
pub(crate) unsafe fn grp_and_count_inline(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: caller guarantees valid `a` and `b`.
    let (_, wa, wb, a_pages, b_pages, a_off, b_off) = unsafe { grp_pair_meta(a, b) };
    let w = wa.min(wb);
    let mut c = 0u64;
    let (mut ra, mut rb) = (0u32, 0u32);
    for j in 0..4usize {
        let (pa, pb) = (a_pages[j], b_pages[j]);
        let mut mm = pa & pb;
        while mm != 0 {
            let below = (mm & mm.wrapping_neg()) - 1;
            let ia = ra + (pa & below).count_ones();
            let ib = rb + (pb & below).count_ones();
            // SAFETY: `ia`/`ib` are valid page indices in `a_off`/`b_off`.
            unsafe {
                let xa = a_off.add((ia as usize) * (wa as usize));
                let xb = b_off.add((ib as usize) * (wb as usize));
                c += if w <= 8 {
                    u64::from((ldn(xa, w) & ldn(xb, w)).count_ones())
                } else {
                    cnt_wide_gen(xa, xb, w)
                };
            }
            mm &= mm - 1;
        }
        ra += pa.count_ones();
        rb += pb.count_ones();
    }
    c
}

#[inline(always)]
pub(crate) unsafe fn grp_count_mask_inline<P>(
    g: *const SiftGrp,
    m: *const u64,
    mut popcount_fn: P,
) -> u64
where
    P: FnMut(*const u8, usize) -> u64,
{
    // SAFETY: caller guarantees valid `g` and optional 4-word `m`.
    let grp = unsafe { &*g };
    // SAFETY: caller guarantees `m` is null or 4 readable u64s.
    let mw = unsafe { load_mask4(m) };
    let w = grp.w;
    let (mut c, mut r) = (0u64, 0u32);
    for (j, &mj) in mw.iter().enumerate() {
        let p = grp.pages[j];
        let mm = p & mj;
        let pc_p = p.count_ones();
        if mm == p {
            // SAFETY: `grp.off` covers `(r + pc_p) * w` bytes.
            c += popcount_fn(
                unsafe { grp.off.add((r as usize) * (w as usize)) },
                (pc_p as usize) * (w as usize),
            );
        } else {
            let mut rem = mm;
            while rem != 0 {
                let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
                // SAFETY: `idx` is a valid page index in `grp.off`.
                let ptr_row = unsafe { grp.off.add((idx as usize) * (w as usize)) };
                c += if w <= 8 {
                    // SAFETY: `ptr_row` readable for `w` bytes.
                    u64::from(unsafe { ldn(ptr_row, w) }.count_ones())
                } else {
                    // SAFETY: `ptr_row` readable for `w` bytes.
                    unsafe { popcount_words_inline(ptr_row, w as usize) }
                };
                rem &= rem - 1;
            }
        }
        r += pc_p;
    }
    c
}

#[inline(always)]
unsafe fn emit_tids_inline(x: *const u8, w: u32, blk: u64, out: *mut u64) -> u32 {
    let mut n = 0u32;
    let mut q = 0u32;
    while q < w {
        // SAFETY: `x` readable for `w` bytes; `out` has room for all set bits.
        unsafe {
            let mut v = if w < 8 {
                ldn(x, w)
            } else {
                ld8(x.add(q as usize))
            };
            while v != 0 {
                *out.add(n as usize) = blk | u64::from(q * 8 + v.trailing_zeros() + 1);
                n += 1;
                v &= v - 1;
            }
        }
        q += 8;
    }
    n
}

#[inline(always)]
pub(crate) unsafe fn grp_tids_inline(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    // SAFETY: caller guarantees valid `g`, optional 4-word `m`, and writable `out`.
    let grp = unsafe { &*g };
    // SAFETY: caller guarantees `m` is null or 4 readable u64s.
    let mw = unsafe { load_mask4(m) };
    let w = grp.w;
    let gbase = u64::from(grp.gid) << (SIFT_GROUP_SHIFT + 16);
    let (mut r, mut n) = (0u32, 0u32);
    for (j, &mj) in mw.iter().enumerate() {
        let p = grp.pages[j];
        let mm = p & mj;
        if mm == p {
            let mut rem = mm;
            while rem != 0 {
                let blk = gbase | (u64::from((j as u32) * 64 + rem.trailing_zeros()) << 16);
                // SAFETY: `r` is a valid page index in `grp.off`; `out.add(n)` is writable.
                n += unsafe {
                    emit_tids_inline(
                        grp.off.add((r as usize) * (w as usize)),
                        w,
                        blk,
                        out.add(n as usize),
                    )
                };
                r += 1;
                rem &= rem - 1;
            }
        } else {
            let mut rem = mm;
            while rem != 0 {
                let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
                let blk = gbase | (u64::from((j as u32) * 64 + rem.trailing_zeros()) << 16);
                // SAFETY: `idx` is a valid page index in `grp.off`; `out.add(n)` is writable.
                n += unsafe {
                    emit_tids_inline(
                        grp.off.add((idx as usize) * (w as usize)),
                        w,
                        blk,
                        out.add(n as usize),
                    )
                };
                rem &= rem - 1;
            }
            r += p.count_ones();
        }
    }
    n
}

#[inline(always)]
pub(crate) unsafe fn grp_ranks_inline(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees valid `src`, `sub`, and writable `rank`.
    let (gs, gu) = unsafe { (&*src, &*sub) };
    let (w, ws) = (gs.w, gu.w);
    let (mut rs, mut done, mut n, mut ks) = (0u32, 0u32, 0u32, 0u32);
    let mut cnt = u64::from(gs.base);
    for j in 0..4usize {
        let p = gs.pages[j];
        let mut mm = gu.pages[j];
        while mm != 0 {
            let is = rs + (p & ((mm & mm.wrapping_neg()) - 1)).count_ones();
            // SAFETY: `is` and `ks` are valid page indices in `gs.off`/`gu.off`.
            unsafe {
                let xs = gs.off.add((is as usize) * (w as usize));
                let xu = gu.off.add((ks as usize) * (ws as usize));
                if w <= 8 {
                    for r in done..is {
                        cnt +=
                            u64::from(ldn(gs.off.add((r as usize) * (w as usize)), w).count_ones());
                    }
                } else {
                    cnt += popcount_words_inline(
                        gs.off.add((done as usize) * (w as usize)),
                        ((is - done) as usize) * (w as usize),
                    );
                }
                done = is;
                let mut before = 0u32;
                let mut q = 0u32;
                while q < ws {
                    let vs = if ws < 8 {
                        ldn(xs, ws)
                    } else {
                        ld8(xs.add(q as usize))
                    };
                    let mut v = if ws < 8 {
                        ldn(xu, ws)
                    } else {
                        ld8(xu.add(q as usize))
                    };
                    while v != 0 {
                        let bit_mask = (v & v.wrapping_neg()) - 1;
                        *rank.add(n as usize) =
                            (cnt + u64::from(before) + u64::from((vs & bit_mask).count_ones()))
                                as u32;
                        n += 1;
                        v &= v - 1;
                    }
                    before += vs.count_ones();
                    q += 8;
                }
            }
            ks += 1;
            mm &= mm - 1;
        }
        rs += p.count_ones();
    }
    n
}

#[inline(always)]
pub(crate) unsafe fn ef_rank_inline(
    highs: *const u8,
    end: *const u8,
    h: u64,
    pos: *mut u64,
) -> u64 {
    // SAFETY: caller guarantees `highs <= end` within one allocation and writable `pos`.
    let bytes = unsafe { end.offset_from(highs) } as usize;
    let nw = bytes.div_ceil(8);
    let (mut zeros, mut ones) = (0u64, 0u64);
    for wi in 0..nw {
        // SAFETY: `highs.add(8 * wi) <= end`.
        let w = unsafe { ld_upto8(highs.add(8 * wi), end) };
        let mut z = !w;
        let nz = u64::from(z.count_ones());
        if zeros + nz >= h {
            let mut r = h - zeros;
            while r > 1 {
                z &= z - 1;
                r -= 1;
            }
            let bit = z.trailing_zeros();
            // SAFETY: `pos` is valid writable u64.
            unsafe { *pos = 64 * (wi as u64) + u64::from(bit) };
            return ones + u64::from((w & ((1u64 << bit) - 1)).count_ones());
        }
        zeros += nz;
        ones += 64 - nz;
    }
    // SAFETY: `pos` is valid writable u64.
    unsafe { *pos = 64 * (nw as u64) };
    ones
}

#[macro_export]
#[doc(hidden)]
macro_rules! bm25_vop_vec_body {
    ($o:expr, $a:expr, $b:expr, $n:expr, $op:expr, $step:expr, $ld:expr, $st:expr, $and:expr, $or:expr, $andnot:expr) => {{
        let mut i = 0usize;
        while i + $step <= $n {
            let va = $ld($a.add(i).cast());
            let vb = $ld($b.add(i).cast());
            let res = match $op {
                $crate::bm25_simd::SIFT_VOP_AND => $and(va, vb),
                $crate::bm25_simd::SIFT_VOP_OR => $or(va, vb),
                _ => $andnot(vb, va),
            };
            $st($o.add(i).cast(), res);
            i += $step;
        }
        $crate::bm25_simd::vop_tail_inline($o, $a, $b, i, $n, $op);
    }};
}

#[macro_export]
#[doc(hidden)]
macro_rules! bm25_ef_pack_vec_body {
    ($args:expr, $step:expr, ($ld:expr, $st:expr, $set1:expr, $init_vk:expr), ($shl:expr, $shr:expr, $sr16:expr, $and:expr, $or:expr, $sub:expr, $add:expr), ($vob:expr, $vl:expr)) => {{
        let mut lo_buf = [0u64; $crate::bm25_simd::SIFT_LIST_BLOCK];
        let mut hi_buf = [0u64; $crate::bm25_simd::SIFT_LIST_BLOCK];
        let m_off = $set1(0xFFFFu64);
        let one = $set1(1u64);
        let vx0 = $set1($args.x0);
        let vmask = $set1((1u64 << $args.l) - 1);
        let vstep = $set1($step);
        let mut vk = $init_vk;
        let mut k = 0u32;
        while k + ($step) <= $args.cnt {
            let tv = $ld($args.t.add(k as usize).cast());
            let blk = $shl($sr16(tv), $vob);
            let off = $sub($and(tv, m_off), one);
            let v = $sub($or(blk, off), vx0);
            if $args.l != 0 {
                $st(lo_buf.as_mut_ptr().add(k as usize).cast(), $and(v, vmask));
            }
            $st(
                hi_buf.as_mut_ptr().add(k as usize).cast(),
                $add($shr(v, $vl), vk),
            );
            vk = $add(vk, vstep);
            k += $step;
        }
        $crate::bm25_simd::ef_pack_tail(&$args, k, &mut lo_buf, &mut hi_buf);
    }};
}

#[macro_export]
#[doc(hidden)]
macro_rules! bm25_bmw_minmax_vec_body {
    ($tf:expr, $dl:expr, $n:expr, $dl_unknown:expr, $max_tf:expr, $min_dl:expr, $tf_step:expr, $dl_step:expr, $zero_tf:expr, $ld_tf:expr, $max_u8:expr, $hmax_u8:expr, $max_u16_init:expr, $ld_dl:expr, $min_u16:expr, $hmin_u16:expr) => {{
        let mut vmtf = $zero_tf;
        let (mut i_tf, mut i_dl) = (0u32, 0u32);
        while i_tf + $tf_step <= $n {
            vmtf = $max_u8(vmtf, $ld_tf($tf.add(i_tf as usize).cast()));
            i_tf += $tf_step;
        }
        let mut mdl = u16::MAX;
        if $dl_unknown == 0 {
            let mut vmdl = $max_u16_init;
            while i_dl + $dl_step <= $n {
                vmdl = $min_u16(vmdl, $ld_dl($dl.add(i_dl as usize).cast()));
                i_dl += $dl_step;
            }
            mdl = $hmin_u16(vmdl);
        }
        $crate::bm25_simd::bmw_minmax_tail(
            $tf,
            $dl,
            (i_tf, i_dl, $n),
            $dl_unknown,
            ($hmax_u8(vmtf), mdl),
            $crate::bm25_simd::BmwMinMaxOut {
                max_tf: $max_tf,
                min_dl: $min_dl,
            },
        );
    }};
}

// ============================================================================
// Exported C-ABI dispatch tables (`sift_kern_scalar`, `sift_kern_avx2`, `sift_kern_avx512`, `sift_kern_neon`)
// ============================================================================

#[unsafe(no_mangle)]
pub static sift_kern_scalar: SiftKernels = crate::bm25_scalar::SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kern_avx2: SiftKernels = crate::bm25_avx2::AVX2_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kern_avx2: SiftKernels = crate::bm25_scalar::SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kern_avx512: SiftKernels = crate::bm25_avx512::AVX512_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kern_avx512: SiftKernels = crate::bm25_scalar::SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_kern_neon: SiftKernels = crate::bm25_neon::NEON_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_kern_neon: SiftKernels = crate::bm25_scalar::SCALAR_TABLE;
