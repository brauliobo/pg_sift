pub use crate::abi::consts::SIFT_GROUP_SHIFT;
use core::ffi::c_int;
use core::ptr;
pub use sift_bm25::bitmap::nbits64;
pub const SIFT_GROUP_PAGES: u64 = 256;
pub const SIFT_VEC_PRED_AND: c_int = 0;
pub const SIFT_VEC_PRED_OR: c_int = 1;
/// C-ABI mirror of `sift_grp` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftGrp {
    pub gid: u32,
    pub w: u32,
    pub base: u32,
    pub n: u32,
    pub pages: [u64; 4],
    pub off: *const u8,
}
sift_pg_base::from_zeros!(SiftGrp);
/// C-ABI mirror of `sift_kernels` in `src/bm25/bitmap/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKernels {
    pub popcount: unsafe extern "C" fn(p: *const u8, n: usize) -> u64,
    pub and2:
        unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp, mask: *const u64, o: *mut SiftGrp, buf: *mut u8),
    pub or2: unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8),
    pub andnot: unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8),
    pub and_count: unsafe extern "C" fn(a: *const SiftGrp, b: *const SiftGrp) -> u64,
    pub count_mask: unsafe extern "C" fn(g: *const SiftGrp, mask: *const u64) -> u64,
    pub tids: unsafe extern "C" fn(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32,
    pub ranks: unsafe extern "C" fn(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32,
    pub vop: unsafe extern "C" fn(o: *mut u64, a: *const u64, b: *const u64, nwords: usize, op: c_int),
    pub ef_rank: unsafe extern "C" fn(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64,
    pub tids_below: unsafe extern "C" fn(t: *const u64, n: u32, lim: u64) -> u32,
    pub om_scan: unsafe extern "C" fn(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32),
}
#[inline(always)]
pub(crate) unsafe fn ld8(p: *const u8) -> u64 {
    unsafe { ptr::read_unaligned(p.cast::<u64>()) }
}
#[inline(always)]
pub(crate) unsafe fn st8(p: *mut u8, x: u64) {
    unsafe { ptr::write_unaligned(p.cast::<u64>(), x) };
}
#[inline(always)]
pub(crate) unsafe fn ld_upto8(p: *const u8, end: *const u8) -> u64 {
    unsafe {
        let avail = end.offset_from(p);
        if avail >= 8 {
            return ld8(p);
        }
        let mut buf = [0u8; 8];
        if avail > 0 {
            sift_pg_base::guard::copy_opt(p, buf.as_mut_ptr(), avail.max(0) as usize);
        }
        u64::from_le_bytes(buf)
    }
}
#[inline(always)]
pub(crate) unsafe fn ldn(p: *const u8, w: u32) -> u64 {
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
    unsafe {
        if p.is_null() || q >= w {
            0
        } else if w < 8 {
            ldn(p, w)
        } else {
            ld8(p.add(q as usize))
        }
    }
}
#[inline(always)]
pub(crate) unsafe fn load_mask4(m: *const u64) -> [u64; 4] {
    if m.is_null() { [u64::MAX; 4] } else { unsafe { [*m, *m.add(1), *m.add(2), *m.add(3)] } }
}
#[inline(always)]
pub(crate) fn grp_pair_meta(ga: &SiftGrp, gb: &SiftGrp) -> (u32, u32, u32, [u64; 4], [u64; 4], *const u8, *const u8) {
    (ga.gid, ga.w, gb.w, ga.pages, gb.pages, ga.off, gb.off)
}
#[inline(always)]
pub(crate) unsafe fn grp_set(o: *mut SiftGrp, gid: u32, w: u32, pages: [u64; 4], off: *const u8) {
    unsafe {
        ptr::write(o, SiftGrp { gid, w, base: 0, n: 0, pages, off });
    }
}
#[inline(always)]
pub(crate) unsafe fn popcount_words_inline(p: *const u8, n: usize) -> u64 {
    sift_simd::bits::bits_count_bytes_scalar(unsafe { sift_pg_base::guard::opt_slice(p, n) })
}
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(always)]
pub(crate) unsafe fn and_wide_gen(d: *mut u8, a: *const u8, b: *const u8, w: u32) -> bool {
    let mut acc = 0u64;
    for q in (0..w).step_by(8) {
        unsafe {
            let x = ld8(a.add(q as usize)) & ld8(b.add(q as usize));
            st8(d.add(q as usize), x);
            acc |= x;
        }
    }
    acc != 0
}
#[inline(always)]
pub(crate) unsafe fn or_wide_gen(d: *mut u8, a: *const u8, wa: u32, b: *const u8, wb: u32, w: u32) {
    for q in (0..w).step_by(8) {
        unsafe { st8(d.add(q as usize), ldq(a, wa, q) | ldq(b, wb, q)) };
    }
}
#[inline(always)]
pub(crate) unsafe fn andnot_wide_gen(d: *mut u8, a: *const u8, b: *const u8, wb: u32, w: u32) -> bool {
    let mut acc = 0u64;
    for q in (0..w).step_by(8) {
        unsafe {
            let x = ld8(a.add(q as usize)) & !ldq(b, wb, q);
            st8(d.add(q as usize), x);
            acc |= x;
        }
    }
    acc != 0
}
#[inline(always)]
pub(crate) unsafe fn cnt_wide_gen(a: *const u8, b: *const u8, w: u32) -> u64 {
    let mut c = 0u64;
    for q in (0..w).step_by(8) {
        c += u64::from((unsafe { ld8(a.add(q as usize)) & ld8(b.add(q as usize)) }).count_ones());
    }
    c
}
#[inline(always)]
pub(crate) unsafe fn grp_and2_inline<F>(
    a: &SiftGrp,
    b: &SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
    mut and_wide: F,
) where
    F: FnMut(*mut u8, *const u8, *const u8, u32) -> bool,
{
    unsafe {
        let (gid, wa, wb, a_pages, b_pages, a_off, b_off) = grp_pair_meta(a, b);
        let mask_words = load_mask4(m);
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
                mm &= mm - 1;
            }
            ra += pa.count_ones();
            rb += pb.count_ones();
        }
        grp_set(o, gid, w, pages, buf);
    }
}
#[inline(always)]
pub(crate) unsafe fn grp_or2_inline<F>(a: &SiftGrp, b: &SiftGrp, o: *mut SiftGrp, buf: *mut u8, mut or_wide: F)
where
    F: FnMut(*mut u8, *const u8, u32, *const u8, u32, u32),
{
    unsafe {
        let (gid, wa, wb, a_pages, b_pages, a_off, b_off) = grp_pair_meta(a, b);
        let w = wa.max(wb);
        let mut pages = [0u64; 4];
        let (mut ia, mut ib, mut k) = (0u32, 0u32, 0u32);
        for j in 0..4usize {
            let (pa, pb) = (a_pages[j], b_pages[j]);
            pages[j] = pa | pb;
            let mut mm = pa | pb;
            while mm != 0 {
                let bit = mm & mm.wrapping_neg();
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
                k += 1;
                mm &= mm - 1;
            }
        }
        grp_set(o, gid, w, pages, buf);
    }
}
#[inline(always)]
pub(crate) unsafe fn grp_andnot_inline<F>(a: &SiftGrp, b: &SiftGrp, o: *mut SiftGrp, buf: *mut u8, mut andnot_wide: F)
where
    F: FnMut(*mut u8, *const u8, *const u8, u32, u32) -> bool,
{
    unsafe {
        let (gid, w, wb, a_pages, b_pages, a_off, b_off) = grp_pair_meta(a, b);
        let wm = w.min(wb);
        let mut pages = [0u64; 4];
        let (mut ia, mut rb, mut k) = (0u32, 0u32, 0u32);
        for j in 0..4usize {
            let (pa, pb) = (a_pages[j], b_pages[j]);
            let mut mm = pa;
            while mm != 0 {
                let bit = mm & mm.wrapping_neg();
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
                ia += 1;
                mm &= mm - 1;
            }
            rb += pb.count_ones();
        }
        grp_set(o, gid, w, pages, buf);
    }
}
#[inline(always)]
pub(crate) unsafe fn grp_and_count_inline(a: &SiftGrp, b: &SiftGrp) -> u64 {
    unsafe {
        let (_, wa, wb, a_pages, b_pages, a_off, b_off) = grp_pair_meta(a, b);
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
                {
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
}
#[inline(always)]
pub(crate) unsafe fn grp_count_mask_inline<P>(grp: &SiftGrp, m: *const u64, mut popcount_fn: P) -> u64
where
    P: FnMut(*const u8, usize) -> u64,
{
    unsafe {
        let mw = load_mask4(m);
        let w = grp.w;
        let (mut c, mut r) = (0u64, 0u32);
        for (j, &mj) in mw.iter().enumerate() {
            let p = grp.pages[j];
            let mm = p & mj;
            let pc_p = p.count_ones();
            if mm == p {
                c += popcount_fn(grp.off.add((r as usize) * (w as usize)), (pc_p as usize) * (w as usize));
            } else {
                let mut rem = mm;
                while rem != 0 {
                    let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
                    let ptr_row = grp.off.add((idx as usize) * (w as usize));
                    c += if w <= 8 {
                        u64::from(ldn(ptr_row, w).count_ones())
                    } else {
                        popcount_words_inline(ptr_row, w as usize)
                    };
                    rem &= rem - 1;
                }
            }
            r += pc_p;
        }
        c
    }
}
#[inline(always)]
unsafe fn emit_tids_inline(x: *const u8, w: u32, blk: u64, out: *mut u64) -> u32 {
    let mut n = 0u32;
    for q in (0..w).step_by(8) {
        unsafe {
            let mut v = if w < 8 { ldn(x, w) } else { ld8(x.add(q as usize)) };
            while v != 0 {
                *out.add(n as usize) = blk | u64::from(q * 8 + v.trailing_zeros() + 1);
                n += 1;
                v &= v - 1;
            }
        }
    }
    n
}
#[inline(always)]
pub(crate) unsafe fn grp_tids_inline(grp: &SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe {
        let mw = load_mask4(m);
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
                    n += emit_tids_inline(grp.off.add((r as usize) * (w as usize)), w, blk, out.add(n as usize));
                    r += 1;
                    rem &= rem - 1;
                }
            } else {
                let mut rem = mm;
                while rem != 0 {
                    let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
                    let blk = gbase | (u64::from((j as u32) * 64 + rem.trailing_zeros()) << 16);
                    n += emit_tids_inline(grp.off.add((idx as usize) * (w as usize)), w, blk, out.add(n as usize));
                    rem &= rem - 1;
                }
                r += p.count_ones();
            }
        }
        n
    }
}
#[inline(always)]
pub(crate) unsafe fn grp_ranks_inline(gs: &SiftGrp, gu: &SiftGrp, rank: *mut u32) -> u32 {
    unsafe {
        let (w, ws) = (gs.w, gu.w);
        let (mut rs, mut done, mut n, mut ks) = (0u32, 0u32, 0u32, 0u32);
        let mut cnt = u64::from(gs.base);
        for j in 0..4usize {
            let p = gs.pages[j];
            let mut mm = gu.pages[j];
            while mm != 0 {
                let is = rs + (p & ((mm & mm.wrapping_neg()) - 1)).count_ones();
                {
                    let xs = gs.off.add((is as usize) * (w as usize));
                    let xu = gu.off.add((ks as usize) * (ws as usize));
                    if w <= 8 {
                        for r in done..is {
                            cnt += u64::from(ldn(gs.off.add((r as usize) * (w as usize)), w).count_ones());
                        }
                    } else {
                        cnt += popcount_words_inline(
                            gs.off.add((done as usize) * (w as usize)),
                            ((is - done) as usize) * (w as usize),
                        );
                    }
                    done = is;
                    let mut before = 0u32;
                    for q in (0..ws).step_by(8) {
                        let vs = if ws < 8 { ldn(xs, ws) } else { ld8(xs.add(q as usize)) };
                        let mut v = if ws < 8 { ldn(xu, ws) } else { ld8(xu.add(q as usize)) };
                        while v != 0 {
                            let bit_mask = (v & v.wrapping_neg()) - 1;
                            *rank.add(n as usize) =
                                (cnt + u64::from(before) + u64::from((vs & bit_mask).count_ones())) as u32;
                            n += 1;
                            v &= v - 1;
                        }
                        before += vs.count_ones();
                    }
                }
                ks += 1;
                mm &= mm - 1;
            }
            rs += p.count_ones();
        }
        n
    }
}
#[inline(always)]
pub(crate) unsafe fn ef_rank_inline(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe {
        let bytes = end.offset_from(highs) as usize;
        let nw = bytes.div_ceil(8);
        let (mut zeros, mut ones) = (0u64, 0u64);
        for wi in 0..nw {
            let w = ld_upto8(highs.add(8 * wi), end);
            let mut z = !w;
            let nz = u64::from(z.count_ones());
            if zeros + nz >= h {
                let mut r = h - zeros;
                while r > 1 {
                    z &= z - 1;
                    r -= 1;
                }
                let bit = z.trailing_zeros();
                *pos = 64 * (wi as u64) + u64::from(bit);
                return ones + u64::from((w & ((1u64 << bit) - 1)).count_ones());
            }
            zeros += nz;
            ones += 64 - nz;
        }
        *pos = 64 * (nw as u64);
        ones
    }
}
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn call_vop(
    o: *mut u64,
    a: *const u64,
    b: *const u64,
    n: usize,
    op: c_int,
    and3: impl FnOnce(&mut [u64], &[u64], &[u64]),
    or3: impl FnOnce(&mut [u64], &[u64], &[u64]),
    andn3: impl FnOnce(&mut [u64], &[u64], &[u64]),
    and2: impl FnOnce(&mut [u64], &[u64]),
    or2: impl FnOnce(&mut [u64], &[u64]),
    andn2: impl FnOnce(&mut [u64], &[u64]),
) {
    use sift_pg_base::guard::{opt_slice, opt_slice_mut};
    if n == 0 || o.is_null() {
        return;
    }
    let oc = o as *const u64;
    if oc == a && oc == b {
        if op != SIFT_VEC_PRED_AND && op != SIFT_VEC_PRED_OR {
            unsafe { opt_slice_mut(o, n) }.fill(0);
        }
        return;
    }
    if oc == a {
        let (out, rhs) = unsafe { (opt_slice_mut(o, n), opt_slice(b, n)) };
        match op {
            SIFT_VEC_PRED_AND => and2(out, rhs),
            SIFT_VEC_PRED_OR => or2(out, rhs),
            _ => andn2(out, rhs),
        }
        return;
    }
    if oc == b {
        let (out, lhs) = unsafe { (opt_slice_mut(o, n), opt_slice(a, n)) };
        match op {
            SIFT_VEC_PRED_AND => and2(out, lhs),
            SIFT_VEC_PRED_OR => or2(out, lhs),
            _ => {
                for (d, &av) in out.iter_mut().zip(lhs) {
                    *d = av & !*d;
                }
            }
        }
        return;
    }
    let (out, sa, sb) = unsafe { (opt_slice_mut(o, n), opt_slice(a, n), opt_slice(b, n)) };
    match op {
        SIFT_VEC_PRED_AND => and3(out, sa, sb),
        SIFT_VEC_PRED_OR => or3(out, sa, sb),
        _ => andn3(out, sa, sb),
    }
}
#[macro_export]
#[doc(hidden)]
macro_rules! bm25_ffi_slots {
    (
        $(#[$feat:meta])*
        popcount = $pop:ident => $pop_k:path;
        vop = $vop:ident => [$and3:path, $or3:path, $andn3:path, $and2:path, $or2:path, $andn2:path];
        tids_below = $tb:ident => $tb_k:path;
        om_scan = $om:ident => $om_k:path;
    ) => {
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn $pop(p: *const u8, n: usize) -> u64 {
            unsafe { $pop_k(sift_pg_base::guard::opt_slice(p, n)) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn $vop(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: core::ffi::c_int) {
            unsafe {
                $crate::bm25::simd::call_vop(
                    o, a, b, n, op,
                    |d, a, b| $and3(d, a, b), |d, a, b| $or3(d, a, b), |d, a, b| $andn3(d, a, b),
                    |d, s| $and2(d, s), |d, s| $or2(d, s), |d, s| $andn2(d, s),
                );
            }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn $tb(t: *const u64, n: u32, lim: u64) -> u32 {
            unsafe { $tb_k(sift_pg_base::guard::opt_slice(t, n as usize), lim) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn $om(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32) {
            unsafe {
                let (c, hi) = $om_k(sift_pg_base::guard::opt_slice(om, nwords as usize));
                (*count, *maxbit) = (c, hi);
            }
        }
    };
}
#[unsafe(no_mangle)]
pub static sift_kern_scalar: SiftKernels = crate::bm25::scalar::SCALAR_TABLE;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kern_avx2: SiftKernels = crate::bm25::avx2::AVX2_TABLE;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kern_avx2: SiftKernels = crate::bm25::scalar::SCALAR_TABLE;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kern_avx512: SiftKernels = crate::bm25::avx512::AVX512_TABLE;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kern_avx512: SiftKernels = crate::bm25::scalar::SCALAR_TABLE;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_kern_neon: SiftKernels = crate::bm25::neon::NEON_TABLE;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_kern_neon: SiftKernels = crate::bm25::scalar::SCALAR_TABLE;
