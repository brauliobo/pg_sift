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
fn ld8_s(s: &[u8]) -> u64 {
    s.first_chunk::<8>().map_or(0, |c| u64::from_le_bytes(*c))
}
#[inline(always)]
fn st8_s(d: &mut [u8], x: u64) {
    if let Some(c) = d.first_chunk_mut::<8>() {
        *c = x.to_le_bytes();
    }
}
#[inline(always)]
fn ld_upto8_s(s: &[u8]) -> u64 {
    if let Some(c) = s.first_chunk::<8>() {
        return u64::from_le_bytes(*c);
    }
    let mut buf = [0u8; 8];
    let n = s.len().min(8);
    buf[..n].copy_from_slice(&s[..n]);
    u64::from_le_bytes(buf)
}
#[inline(always)]
fn ldn_s(s: &[u8], w: u32) -> u64 {
    match w {
        1 => u64::from(s.first().copied().unwrap_or(0)),
        2 => s.first_chunk::<2>().map_or(0, |c| u64::from(u16::from_le_bytes(*c))),
        4 => s.first_chunk::<4>().map_or(0, |c| u64::from(u32::from_le_bytes(*c))),
        _ => ld8_s(s),
    }
}
#[inline(always)]
fn stn_s(d: &mut [u8], w: u32, x: u64) {
    match w {
        1 => {
            if let Some(b) = d.first_mut() {
                *b = x as u8;
            }
        }
        2 => {
            if let Some(c) = d.first_chunk_mut::<2>() {
                *c = (x as u16).to_le_bytes();
            }
        }
        4 => {
            if let Some(c) = d.first_chunk_mut::<4>() {
                *c = (x as u32).to_le_bytes();
            }
        }
        _ => st8_s(d, x),
    }
}
#[inline(always)]
fn ldq_s(s: &[u8], q: usize) -> u64 {
    if s.is_empty() || q >= s.len() {
        0
    } else if s.len() < 8 {
        ldn_s(s, s.len() as u32)
    } else {
        ld8_s(&s[q..])
    }
}
#[inline(always)]
fn grp_npages(pages: [u64; 4]) -> usize {
    (pages[0].count_ones() + pages[1].count_ones() + pages[2].count_ones() + pages[3].count_ones()) as usize
}
pub(crate) struct BitmapGroupRef<'a> {
    gid: u32,
    base: u32,
    pages: [u64; 4],
    w: u32,
    pub(crate) bytes: &'a [u8],
}
impl SiftGrp {
    // SAFETY: off holds one initialized row per set page for this kernel call.
    #[inline(always)]
    pub(crate) fn view(&self) -> BitmapGroupRef<'_> {
        let bytes = unsafe { sift_pg_base::guard::opt_slice(self.off, grp_npages(self.pages) * self.w as usize) };
        BitmapGroupRef { gid: self.gid, base: self.base, pages: self.pages, w: self.w, bytes }
    }
}
#[inline(always)]
fn row_slice(bytes: &[u8], idx: u32, w: u32) -> &[u8] {
    let from = (idx as usize) * (w as usize);
    bytes.get(from..from + (w as usize)).unwrap_or(&[])
}
#[inline(always)]
pub(crate) unsafe fn load_mask4(m: *const u64) -> [u64; 4] {
    if m.is_null() { [u64::MAX; 4] } else { unsafe { crate::guard::opt_slice(m, 4).try_into().unwrap_or([0; 4]) } }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(always)]
pub(crate) fn and_wide_gen(d: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    let mut acc = 0u64;
    for ((dc, ac), bc) in d.chunks_exact_mut(8).zip(a.chunks_exact(8)).zip(b.chunks_exact(8)) {
        let x = ld8_s(ac) & ld8_s(bc);
        st8_s(dc, x);
        acc |= x;
    }
    acc != 0
}
#[inline(always)]
pub(crate) fn or_wide_gen(d: &mut [u8], a: &[u8], b: &[u8]) {
    for (qi, dc) in d.chunks_exact_mut(8).enumerate() {
        let q = qi * 8;
        st8_s(dc, ldq_s(a, q) | ldq_s(b, q));
    }
}
#[inline(always)]
pub(crate) fn andnot_wide_gen(d: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    let mut acc = 0u64;
    for ((qi, dc), ac) in d.chunks_exact_mut(8).enumerate().zip(a.chunks_exact(8)) {
        let x = ld8_s(ac) & !ldq_s(b, qi * 8);
        st8_s(dc, x);
        acc |= x;
    }
    acc != 0
}
#[inline(always)]
fn cnt_wide_gen(a: &[u8], b: &[u8]) -> u64 {
    a.chunks_exact(8).zip(b.chunks_exact(8)).map(|(ac, bc)| u64::from((ld8_s(ac) & ld8_s(bc)).count_ones())).sum()
}
enum Destination<'a> {
    Separate(&'a mut [core::mem::MaybeUninit<u8>]),
    InPlace(&'a mut [u8]),
}
impl Destination<'_> {
    #[inline(always)]
    fn write(&mut self, start: usize, row: &[u8]) {
        let range = start..start + row.len();
        match self {
            Self::Separate(bytes) => {
                bytes[range].write_copy_of_slice(row);
            }
            Self::InPlace(bytes) => bytes[range].copy_from_slice(row),
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) enum GroupOp {
    And,
    Or,
    AndNot,
}

#[inline(always)]
pub(crate) unsafe fn combine(
    a: &SiftGrp,
    b: &SiftGrp,
    mask: [u64; 4],
    op: GroupOp,
    buf: *mut u8,
    wide: impl FnMut(&mut [u8], &[u8], &[u8]) -> bool,
) -> SiftGrp {
    let w = match op {
        GroupOp::And => a.w.min(b.w),
        GroupOp::Or => a.w.max(b.w),
        GroupOp::AndNot => a.w,
    };
    let candidates = core::array::from_fn(|i| match op {
        GroupOp::And => a.pages[i] & b.pages[i] & mask[i],
        GroupOp::Or => a.pages[i] | b.pages[i],
        GroupOp::AndNot => a.pages[i],
    });
    // and2_self compacts the left input in place. Never borrow that buffer twice.
    let (left, dst) = unsafe {
        if ptr::eq(a.off, buf) && !buf.is_null() {
            (&[][..], Destination::InPlace(sift_pg_base::guard::opt_slice_mut(buf, grp_npages(a.pages) * a.w as usize)))
        } else {
            (
                a.view().bytes,
                Destination::Separate(sift_pg_base::guard::opt_slice_mut(
                    buf.cast(),
                    grp_npages(candidates) * w as usize,
                )),
            )
        }
    };
    let lhs = BitmapGroupRef { gid: a.gid, base: a.base, w: a.w, pages: a.pages, bytes: left };
    let pages = combine_rows(lhs, b.view(), candidates, w, op, dst, wide);
    SiftGrp { gid: a.gid, w, base: 0, n: 0, pages, off: buf }
}
#[inline(always)]
fn combine_rows(
    a: BitmapGroupRef<'_>,
    b: BitmapGroupRef<'_>,
    mut pages: [u64; 4],
    w: u32,
    op: GroupOp,
    mut dst: Destination<'_>,
    mut wide: impl FnMut(&mut [u8], &[u8], &[u8]) -> bool,
) -> [u64; 4] {
    let (mut ra, mut rb, mut written) = (0u32, 0u32, 0usize);
    let mut row = [0u8; 64];
    let row = &mut row[..w as usize];
    for (j, page) in pages.iter_mut().enumerate() {
        let (pa, pb) = (a.pages[j], b.pages[j]);
        let mut mm = *page;
        while mm != 0 {
            let bit = mm & mm.wrapping_neg();
            let left = match &dst {
                Destination::InPlace(bytes) => &bytes[..],
                _ => a.bytes,
            };
            let x = if pa & bit == 0 { &[][..] } else { row_slice(left, ra + (pa & (bit - 1)).count_ones(), a.w) };
            let y = if pb & bit == 0 { &[][..] } else { row_slice(b.bytes, rb + (pb & (bit - 1)).count_ones(), b.w) };
            let x = &x[..x.len().min(row.len())];
            let y = &y[..y.len().min(row.len())];
            let keep = if w <= 8 {
                let (x, y) = (ldn_s(x, x.len() as u32), ldn_s(y, y.len() as u32));
                let v = match op {
                    GroupOp::And => x & y,
                    GroupOp::Or => x | y,
                    GroupOp::AndNot => x & !y,
                };
                stn_s(row, w, v);
                matches!(op, GroupOp::Or) || v != 0
            } else {
                wide(row, x, y)
            };
            if keep {
                dst.write(written, row);
                written += row.len();
            } else {
                *page &= !bit;
            }
            mm &= mm - 1;
        }
        ra += pa.count_ones();
        rb += pb.count_ones();
    }
    pages
}
#[inline(always)]
pub(crate) fn grp_and_count_inline(a: BitmapGroupRef<'_>, b: BitmapGroupRef<'_>) -> u64 {
    let w = a.w.min(b.w);
    let (a_bytes, b_bytes) = (a.bytes, b.bytes);
    let mut c = 0u64;
    let (mut ra, mut rb) = (0u32, 0u32);
    for j in 0..4usize {
        let (pa, pb) = (a.pages[j], b.pages[j]);
        let mut mm = pa & pb;
        while mm != 0 {
            let below = (mm & mm.wrapping_neg()) - 1;
            let ia = ra + (pa & below).count_ones();
            let ib = rb + (pb & below).count_ones();
            let xa = row_slice(a_bytes, ia, a.w);
            let xb = row_slice(b_bytes, ib, b.w);
            c += if w <= 8 {
                u64::from((ldn_s(xa, w) & ldn_s(xb, w)).count_ones())
            } else {
                cnt_wide_gen(&xa[..w as usize], &xb[..w as usize])
            };
            mm &= mm - 1;
        }
        ra += pa.count_ones();
        rb += pb.count_ones();
    }
    c
}
#[inline(always)]
pub(crate) fn grp_count_mask_inline<P>(grp: BitmapGroupRef<'_>, mw: [u64; 4], mut popcount_fn: P) -> u64
where
    P: FnMut(&[u8]) -> u64,
{
    let bytes = grp.bytes;
    let w = grp.w;
    let (mut c, mut r) = (0u64, 0u32);
    for (j, &mj) in mw.iter().enumerate() {
        let p = grp.pages[j];
        let mm = p & mj;
        let pc_p = p.count_ones();
        if mm == p {
            let from = (r as usize) * (w as usize);
            let len = (pc_p as usize) * (w as usize);
            c += popcount_fn(bytes.get(from..from + len).unwrap_or(&[]));
        } else {
            let mut rem = mm;
            while rem != 0 {
                let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
                let row = row_slice(bytes, idx, w);
                c += if w <= 8 {
                    u64::from(ldn_s(row, w).count_ones())
                } else {
                    sift_simd::bits::bits_count_bytes_scalar(row)
                };
                rem &= rem - 1;
            }
        }
        r += pc_p;
    }
    c
}
#[inline(always)]
pub(crate) fn grp_tids_inline(grp: BitmapGroupRef<'_>, mw: [u64; 4], mut emit: impl FnMut(u32, u64)) -> u32 {
    let gbase = u64::from(grp.gid) << (SIFT_GROUP_SHIFT + 16);
    let (mut r, mut n) = (0u32, 0u32);
    for (j, &p) in grp.pages.iter().enumerate() {
        let mut rem = p & mw[j];
        while rem != 0 {
            let idx = r + (p & ((rem & rem.wrapping_neg()) - 1)).count_ones();
            let blk = gbase | (u64::from((j as u32) * 64 + rem.trailing_zeros()) << 16);
            for (q, chunk) in row_slice(grp.bytes, idx, grp.w).chunks(8).enumerate() {
                let mut v = ld_upto8_s(chunk);
                while v != 0 {
                    emit(n, blk | (q as u64 * 64 + u64::from(v.trailing_zeros()) + 1));
                    n += 1;
                    v &= v - 1;
                }
            }
            rem &= rem - 1;
        }
        r += p.count_ones();
    }
    n
}
#[inline(always)]
pub(crate) fn grp_ranks_inline(gs: BitmapGroupRef<'_>, gu: BitmapGroupRef<'_>, mut emit: impl FnMut(u32, u32)) -> u32 {
    let (gs_bytes, gu_bytes) = (gs.bytes, gu.bytes);
    let (w, ws) = (gs.w, gu.w);
    let (mut rs, mut done, mut n, mut ks) = (0u32, 0u32, 0u32, 0u32);
    let mut cnt = u64::from(gs.base);
    for j in 0..4usize {
        let p = gs.pages[j];
        let mut mm = gu.pages[j];
        while mm != 0 {
            let is = rs + (p & ((mm & mm.wrapping_neg()) - 1)).count_ones();
            let xs = row_slice(gs_bytes, is, w);
            let xu = row_slice(gu_bytes, ks, ws);
            if w <= 8 {
                for r in done..is {
                    cnt += u64::from(ldn_s(row_slice(gs_bytes, r, w), w).count_ones());
                }
            } else {
                let from = (done as usize) * (w as usize);
                let len = ((is - done) as usize) * (w as usize);
                cnt += sift_simd::bits::bits_count_bytes_scalar(gs_bytes.get(from..from + len).unwrap_or(&[]));
            }
            done = is;
            let mut before = 0u32;
            for q in (0..ws).step_by(8) {
                let vs = if ws < 8 { ldn_s(xs, ws) } else { ld8_s(xs.get(q as usize..).unwrap_or(&[])) };
                let mut v = if ws < 8 { ldn_s(xu, ws) } else { ld8_s(xu.get(q as usize..).unwrap_or(&[])) };
                while v != 0 {
                    let bit_mask = (v & v.wrapping_neg()) - 1;
                    emit(n, (cnt + u64::from(before) + u64::from((vs & bit_mask).count_ones())) as u32);
                    n += 1;
                    v &= v - 1;
                }
                before += vs.count_ones();
            }
            ks += 1;
            mm &= mm - 1;
        }
        rs += p.count_ones();
    }
    n
}
#[inline(always)]
fn ef_rank_slice(highs: &[u8], h: u64) -> (u64, u64) {
    let nw = highs.len().div_ceil(8);
    let (mut zeros, mut ones) = (0u64, 0u64);
    for (wi, chunk) in highs.chunks(8).enumerate() {
        let w = ld_upto8_s(chunk);
        let mut z = !w;
        let nz = u64::from(z.count_ones());
        if zeros + nz >= h {
            let mut r = h - zeros;
            while r > 1 {
                z &= z - 1;
                r -= 1;
            }
            let bit = z.trailing_zeros();
            return (ones + u64::from((w & ((1u64 << bit) - 1)).count_ones()), 64 * (wi as u64) + u64::from(bit));
        }
        zeros += nz;
        ones += 64 - nz;
    }
    (ones, 64 * (nw as u64))
}
#[inline(always)]
pub(crate) unsafe fn ef_rank_inline(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe {
        let len = end.offset_from(highs).max(0) as usize;
        let (ones, bit_pos) = ef_rank_slice(sift_pg_base::guard::opt_slice(highs, len), h);
        *pos = bit_pos;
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
    unsafe {
        if oc == a && oc == b {
            if op != SIFT_VEC_PRED_AND && op != SIFT_VEC_PRED_OR {
                opt_slice_mut(o, n).fill(0);
            }
            return;
        }
        if oc == a {
            let (out, rhs) = (opt_slice_mut(o, n), opt_slice(b, n));
            match op {
                SIFT_VEC_PRED_AND => and2(out, rhs),
                SIFT_VEC_PRED_OR => or2(out, rhs),
                _ => andn2(out, rhs),
            }
            return;
        }
        if oc == b {
            let (out, lhs) = (opt_slice_mut(o, n), opt_slice(a, n));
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
        let (out, sa, sb) = (opt_slice_mut(o, n), opt_slice(a, n), opt_slice(b, n));
        match op {
            SIFT_VEC_PRED_AND => and3(out, sa, sb),
            SIFT_VEC_PRED_OR => or3(out, sa, sb),
            _ => andn3(out, sa, sb),
        }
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
#[macro_export]
#[doc(hidden)]
macro_rules! bm25_grp_table {
    (
        $(#[$feat:meta])*
        pub const $table:ident;
        popcount = $pop:ident => $pop_k:path;
        vop = $vop:ident => [$and3:path, $or3:path, $andn3:path, $and2:path, $or2:path, $andn2:path];
        tids_below = $tb:ident => $tb_k:path;
        om_scan = $om:ident => $om_k:path;
        and_wide = $and_w:path;
    ) => {
        use $crate::bm25::simd::{combine,GroupOp,load_mask4};
        $crate::bm25_ffi_slots! {
            $(#[$feat])*
            popcount = $pop => $pop_k;
            vop = $vop => [$and3, $or3, $andn3, $and2, $or2, $andn2];
            tids_below = $tb => $tb_k;
            om_scan = $om => $om_k;
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_and2(
            a: *const $crate::bm25::simd::SiftGrp,
            b: *const $crate::bm25::simd::SiftGrp,
            m: *const u64,
            o: *mut $crate::bm25::simd::SiftGrp,
            buf: *mut u8,
        ) {
            unsafe { o.write(combine(&*a,&*b,load_mask4(m),GroupOp::And,buf,|d,x,y| $and_w(d,x,y))) };
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_or2(
            a: *const $crate::bm25::simd::SiftGrp,
            b: *const $crate::bm25::simd::SiftGrp,
            o: *mut $crate::bm25::simd::SiftGrp,
            buf: *mut u8,
        ) {
            unsafe { o.write(combine(&*a,&*b,[!0;4],GroupOp::Or,buf,|d,x,y| { $crate::bm25::simd::or_wide_gen(d,x,y); true })) };
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_andnot(
            a: *const $crate::bm25::simd::SiftGrp,
            b: *const $crate::bm25::simd::SiftGrp,
            o: *mut $crate::bm25::simd::SiftGrp,
            buf: *mut u8,
        ) {
            unsafe { o.write(combine(&*a,&*b,[!0;4],GroupOp::AndNot,buf,$crate::bm25::simd::andnot_wide_gen)) };
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_and_count(
            a: *const $crate::bm25::simd::SiftGrp,
            b: *const $crate::bm25::simd::SiftGrp,
        ) -> u64 {
            unsafe { $crate::bm25::simd::grp_and_count_inline((*a).view(),(*b).view()) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_count_mask(g: *const $crate::bm25::simd::SiftGrp, m: *const u64) -> u64 {
            unsafe { $crate::bm25::simd::grp_count_mask_inline((*g).view(),load_mask4(m), |s| $pop_k(s)) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_tids(g: *const $crate::bm25::simd::SiftGrp, m: *const u64, out: *mut u64) -> u32 {
            unsafe { $crate::bm25::simd::grp_tids_inline((*g).view(),load_mask4(m),|i,t| out.add(i as usize).write(t)) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_ranks(
            src: *const $crate::bm25::simd::SiftGrp,
            sub: *const $crate::bm25::simd::SiftGrp,
            rank: *mut u32,
        ) -> u32 {
            unsafe { $crate::bm25::simd::grp_ranks_inline((*src).view(),(*sub).view(),|i,r| rank.add(i as usize).write(r)) }
        }
        #[inline(never)]
        $(#[$feat])*
        unsafe extern "C" fn grp_ef_rank(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
            unsafe { $crate::bm25::simd::ef_rank_inline(highs, end, h, pos) }
        }
        pub const $table: $crate::bm25::simd::SiftKernels = $crate::bm25::simd::SiftKernels {
            popcount: $pop,
            and2: grp_and2,
            or2: grp_or2,
            andnot: grp_andnot,
            and_count: grp_and_count,
            count_mask: grp_count_mask,
            tids: grp_tids,
            ranks: grp_ranks,
            vop: $vop,
            ef_rank: grp_ef_rank,
            tids_below: $tb,
            om_scan: $om,
        };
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
