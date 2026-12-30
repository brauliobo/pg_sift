use crate::abi::agg::CSiftWinFuncSpec;
use crate::abi::vec::{CSiftI128, SVEC_F64, SVEC_I32, SVEC_I64};
use crate::c::sift_host_limit_get;
use crate::win::stream_abi::{
    SIFT_WIN_FRAME_UNBOUNDED, SIFT_WIN_MAX_OFFSET, SWIN_AVG, SWIN_COUNT, SWIN_COUNT_STAR,
    SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD, SWIN_MAX, SWIN_MIN, SWIN_RANK,
    SWIN_ROW_NUMBER, SWIN_SUM, sift_win_avg_integer,
};
use core::ffi::{c_int, c_void};
use sift_abi::float::f8_cmp;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_core::sys::runtime::shm_par::sift_err_fill;
const RUN_LEN: usize = 8;
pub use sift_pg_base::abi::consts::SIFT_ERR_SERIAL;
use sift_pg_core::sys::runtime::arena::SIFT_ERR_CORRUPT;
/// C-ABI mirror of `SiftParWinKey` (`src/agg/par/ffi.h`, size 3).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParWinKey {
    pub desc: bool,
    pub nulls_first: bool,
    pub f64_key: bool,
}
/// C-ABI mirror of `SiftParWinSpec` (`src/agg/par/ffi.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParWinSpec {
    pub n_ord: c_int,
    pub ord: *const CSiftParWinKey,
    pub nfuncs: c_int,
    pub func: *const u8,
}
pub use crate::win::stream_abi::CSiftWinVal;
/// C-ABI mirror of `SiftParWinItem` (`src/agg/par/ffi.h`, size 104).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParWinItem {
    pub n: u32,
    pub nparts: u32,
    pub pstart: *const u32,
    pub tag: *const u64,
    pub ord: *const *const i64,
    pub ord_null: *const *const u8,
    pub arg: *const *const i64,
    pub arg_null: *const *const u8,
    pub perm: *mut u32,
    pub tmp: *mut u32,
    pub peer: *mut u8,
    pub otag: *mut u64,
    pub res: *mut CSiftWinVal,
    pub res_nulls: *mut bool,
}
#[derive(Copy, Clone)]
struct FuncMeta {
    kind: u32,
    arg_type: u32,
    range_frame: bool,
    rows_frame: bool,
    frame_start: i32,
    frame_end: i32,
    offset: u32,
    has_default: bool,
    default_val: CSiftWinVal,
}
impl FuncMeta {
    #[inline]
    unsafe fn load(base: *const u8, f: usize) -> Self {
        let p = unsafe { &*base.cast::<CSiftWinFuncSpec>().add(f) };
        Self {
            kind: p.kind,
            arg_type: p.arg_type,
            range_frame: p.range_frame,
            rows_frame: p.rows_frame,
            frame_start: p.frame_start,
            frame_end: p.frame_end,
            offset: p.offset,
            has_default: p.has_default,
            default_val: p.default_val,
        }
    }
}
pub unsafe fn sift_par_win_func_ok(fn_raw: *const c_void) -> bool {
    unsafe {
        let fm = FuncMeta::load(fn_raw.cast(), 0);
        let flt = fm.arg_type == SVEC_F64;
        if fm.rows_frame
            && (fm.kind == SWIN_MIN || fm.kind == SWIN_MAX)
            && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
            && (fm.frame_end - fm.frame_start) > 256
        {
            return false;
        }
        match fm.kind {
            SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK | SWIN_COUNT_STAR => true,
            SWIN_LAG | SWIN_LEAD => {
                let lim = sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) as u32;
                fm.offset <= lim && (flt || fm.arg_type == SVEC_I32 || fm.arg_type == SVEC_I64)
            }
            _ => flt || fm.arg_type == SVEC_I32 || fm.arg_type == SVEC_I64,
        }
    }
}
struct Part<'a> {
    sp: &'a CSiftParWinSpec,
    it: &'a CSiftParWinItem,
    lo: usize,
    hi: usize,
}
impl Part<'_> {
    #[inline]
    unsafe fn key_cmp(&self, k: usize, a: usize, b: usize) -> i32 {
        unsafe {
            let key = &*self.sp.ord.add(k);
            let na = *(*self.it.ord_null.add(k)).add(a);
            let nb = *(*self.it.ord_null.add(k)).add(b);
            if (na | nb) != 0 {
                return if na == nb {
                    0
                } else if (na != 0) == key.nulls_first {
                    -1
                } else {
                    1
                };
            }
            let x = *(*self.it.ord.add(k)).add(a);
            let y = *(*self.it.ord.add(k)).add(b);
            let r = if key.f64_key {
                f8_cmp(f64::from_bits(x as u64), f64::from_bits(y as u64))
            } else if x < y {
                -1
            } else {
                i32::from(x > y)
            };
            if key.desc { -r } else { r }
        }
    }
    #[inline]
    unsafe fn row_cmp(&self, a: usize, b: usize) -> i32 {
        for k in 0..(self.sp.n_ord as usize) {
            let r = unsafe { self.key_cmp(k, a, b) };
            if r != 0 {
                return r;
            }
        }
        0
    }
    fn insertion_sort(&self, v: &mut [u32]) {
        for i in 1..v.len() {
            let x = v[i];
            let mut j = i;
            while j > 0 && unsafe { self.row_cmp(v[j - 1] as usize, x as usize) } > 0 {
                v[j] = v[j - 1];
                j -= 1;
            }
            v[j] = x;
        }
    }
    fn merge(&self, src: &[u32], dst: &mut [u32], lo: usize, mid: usize, hi: usize) {
        let (mut i, mut j) = (lo, mid);
        for slot in &mut dst[lo..hi] {
            let take_j = i >= mid
                || (j < hi && unsafe { self.row_cmp(src[j] as usize, src[i] as usize) } < 0);
            let from = if take_j { &mut j } else { &mut i };
            *slot = src[*from];
            *from += 1;
        }
    }
    fn sort_rows(&self, v: &mut [u32], tmp: &mut [u32]) {
        let n = v.len();
        for chunk in v.chunks_mut(RUN_LEN) {
            self.insertion_sort(chunk);
        }
        let mut in_v = true;
        for width in
            core::iter::successors(Some(RUN_LEN), |&w| w.checked_mul(2)).take_while(|&w| w < n)
        {
            let (src, dst) = if in_v {
                (&*v, &mut *tmp)
            } else {
                (&*tmp, &mut *v)
            };
            for lo in (0..n).step_by(2 * width) {
                self.merge(src, dst, lo, (lo + width).min(n), (lo + 2 * width).min(n));
            }
            in_v = !in_v;
        }
        if !in_v {
            v.copy_from_slice(tmp);
        }
    }
    unsafe fn order_partition(&self) {
        unsafe {
            let n = self.hi - self.lo;
            let perm = opt_slice_mut(self.it.perm.add(self.lo), n);
            for (idx, p) in perm.iter_mut().enumerate() {
                *p = (self.lo + idx) as u32;
            }
            let sorted =
                self.sp.n_ord <= 0 || ((self.lo + 1)..self.hi).all(|i| self.row_cmp(i - 1, i) <= 0);
            if !sorted {
                let tmp = opt_slice_mut(self.it.tmp.add(self.lo), n);
                self.sort_rows(perm, tmp);
            }
            let otag = opt_slice_mut(self.it.otag.add(self.lo), n);
            let tag = opt_slice(self.it.tag, self.it.n as usize);
            for (ot, &r) in otag.iter_mut().zip(perm.iter()) {
                *ot = tag[r as usize];
            }
        }
    }
    unsafe fn mark_peers(&self) {
        unsafe {
            let n = self.hi - self.lo;
            let perm = opt_slice(self.it.perm.add(self.lo), n);
            let peer = opt_slice_mut(self.it.peer.add(self.lo), n);
            peer[0] = 1;
            for i in 1..n {
                let (prev, cur) = (perm[i - 1] as usize, perm[i] as usize);
                peer[i] = u8::from(
                    (0..(self.sp.n_ord as usize)).any(|k| self.key_cmp(k, prev, cur) != 0),
                );
            }
        }
    }
    #[inline]
    unsafe fn put(&self, o: usize, f: usize, v: CSiftWinVal, null: bool) {
        let idx = o * (self.sp.nfuncs as usize) + f;
        unsafe {
            *self.it.res.add(idx) = v;
            *self.it.res_nulls.add(idx) = null;
        }
    }
    #[inline]
    unsafe fn put_arg(&self, o: usize, f: usize, fm: &FuncMeta, row: usize) {
        unsafe {
            let is_null = *(*self.it.arg_null.add(f)).add(row) != 0;
            let val = if is_null {
                CSiftWinVal::default()
            } else {
                let x = *(*self.it.arg.add(f)).add(row);
                if fm.arg_type == SVEC_F64 {
                    CSiftWinVal::from_f64(f64::from_bits(x as u64))
                } else {
                    CSiftWinVal::from_i64(x)
                }
            };
            self.put(o, f, val, is_null);
        }
    }
    unsafe fn run_ranks(&self, f: usize, fm: &FuncMeta) {
        let (mut rank, mut dense) = (0i64, 0i64);
        let peers = unsafe { opt_slice(self.it.peer.add(self.lo), self.hi - self.lo) };
        for (at, &peer) in peers.iter().enumerate() {
            if peer != 0 {
                rank = at as i64 + 1;
                dense += 1;
            }
            let val = match fm.kind {
                SWIN_ROW_NUMBER => at as i64 + 1,
                SWIN_RANK => rank,
                _ => dense,
            };
            unsafe { self.put(self.lo + at, f, CSiftWinVal::from_i64(val), false) };
        }
    }
    unsafe fn run_shifted(&self, f: usize, fm: &FuncMeta) {
        let n = self.hi - self.lo;
        let perm = unsafe { opt_slice(self.it.perm.add(self.lo), n) };
        let def_val = if fm.has_default {
            fm.default_val
        } else {
            CSiftWinVal::default()
        };
        for at in 0..n {
            let o = self.lo + at;
            unsafe {
                if fm.kind == SWIN_FIRST_VALUE {
                    self.put_arg(o, f, fm, perm[0] as usize);
                } else if fm.offset == 0 {
                    self.put_arg(o, f, fm, perm[at] as usize);
                } else if fm.kind == SWIN_LAG {
                    if at >= fm.offset as usize {
                        self.put_arg(o, f, fm, perm[at - fm.offset as usize] as usize);
                    } else {
                        self.put(o, f, def_val, !fm.has_default);
                    }
                } else if (at as u64) + u64::from(fm.offset) < n as u64 {
                    self.put_arg(o, f, fm, perm[at + fm.offset as usize] as usize);
                } else {
                    self.put(o, f, def_val, !fm.has_default);
                }
            }
        }
    }
    unsafe fn fold_row(&self, f: usize, fm: &FuncMeta, s: &mut WinFold, row: usize) -> bool {
        if fm.kind == SWIN_COUNT_STAR {
            s.count += 1;
            return true;
        }
        if unsafe { *(*self.it.arg_null.add(f)).add(row) } != 0 {
            return true;
        }
        let raw = unsafe { *(*self.it.arg.add(f)).add(row) };
        let flt = fm.arg_type == SVEC_F64;
        if fm.kind == SWIN_SUM || fm.kind == SWIN_AVG {
            if flt {
                let x = f64::from_bits(raw as u64);
                if s.count == 0 {
                    s.sum_f = x;
                } else {
                    let r = s.sum_f + x;
                    if r.is_infinite() && !s.sum_f.is_infinite() && !x.is_infinite() {
                        return false;
                    }
                    s.sum_f = r;
                }
            } else {
                s.sum = s.sum.wrapping_add(i128::from(raw) as u128);
            }
        } else if fm.kind == SWIN_MIN || fm.kind == SWIN_MAX {
            let x = if flt {
                CSiftWinVal::from_f64(f64::from_bits(raw as u64))
            } else {
                CSiftWinVal::from_i64(raw)
            };
            crate::win::stream::win_minmax_update_words(
                &mut s.mm.raw,
                s.count,
                x.raw,
                flt,
                fm.kind == SWIN_MIN,
            );
        }
        s.count += 1;
        true
    }
    unsafe fn fold_row_checked(
        &self,
        f: usize,
        fm: &FuncMeta,
        s: &mut WinFold,
        row: usize,
        err: *mut c_void,
    ) -> bool {
        unsafe {
            if !self.fold_row(f, fm, s, row) {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_SERIAL,
                    0,
                    0,
                    c"a float8 sum overflows: the backend raises it".as_ptr(),
                );
                return false;
            }
            true
        }
    }
    unsafe fn snapshot_checked(
        fm: &FuncMeta,
        s: &WinFold,
        err: *mut c_void,
    ) -> Option<(CSiftWinVal, bool)> {
        unsafe {
            let mut v = CSiftWinVal::default();
            let mut ok = true;
            let have = snapshot(fm, s, &mut v, &mut ok);
            if !ok {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_CORRUPT,
                    0,
                    0,
                    c"the average of integers does not fit".as_ptr(),
                );
                return None;
            }
            Some((v, have))
        }
    }
    unsafe fn run_framed(&self, f: usize, fm: &FuncMeta, err: *mut c_void) -> bool {
        unsafe {
            let n = self.hi - self.lo;
            let perm = opt_slice(self.it.perm.add(self.lo), n);
            let peer = opt_slice(self.it.peer.add(self.lo), n);
            let mut s = WinFold::default();
            let mut o = 0usize;
            loop {
                if o >= n {
                    break;
                }
                let to = if fm.range_frame {
                    ((o + 1)..n).find(|&t| peer[t] != 0).unwrap_or(n)
                } else {
                    o + 1
                };
                for &row in &perm[o..to] {
                    if !self.fold_row_checked(f, fm, &mut s, row as usize, err) {
                        return false;
                    }
                }
                let Some((v, have)) = Self::snapshot_checked(fm, &s, err) else {
                    return false;
                };
                for r in o..to {
                    self.put(self.lo + r, f, v, !have);
                }
                o = to;
            }
            true
        }
    }
    unsafe fn run_framed_rows_bounded(&self, f: usize, fm: &FuncMeta, err: *mut c_void) -> bool {
        unsafe {
            let flt = fm.arg_type == SVEC_F64;
            let plen = self.hi - self.lo;
            let perm = opt_slice(self.it.perm.add(self.lo), plen);
            let total_n = self.it.n as usize;
            let arg_null = if fm.kind == SWIN_COUNT_STAR {
                &[]
            } else {
                opt_slice(*self.it.arg_null.add(f), total_n)
            };
            let arg_vals = if fm.kind == SWIN_COUNT_STAR {
                &[]
            } else {
                opt_slice(*self.it.arg.add(f), total_n)
            };
            let mut dq = [0usize; 512];
            let mut dq_head = 0usize;
            let mut dq_tail = 0usize;
            let mut win_lo = 0usize;
            let mut win_hi = 0usize;
            let mut s = WinFold::default();
            for i in 0..plen {
                let mut s_lo = if fm.frame_start == SIFT_WIN_FRAME_UNBOUNDED {
                    0i64
                } else {
                    (i as i64) + i64::from(fm.frame_start)
                };
                let mut s_hi = (i as i64) + i64::from(fm.frame_end);
                if s_lo < 0 {
                    s_lo = 0;
                }
                if s_hi >= plen as i64 {
                    s_hi = (plen as i64) - 1;
                }
                if s_lo > s_hi {
                    if fm.kind == SWIN_COUNT_STAR || fm.kind == SWIN_COUNT {
                        self.put(self.lo + i, f, CSiftWinVal::from_i64(0), false);
                    } else {
                        self.put(self.lo + i, f, CSiftWinVal::default(), true);
                    }
                    continue;
                }
                let lo = s_lo as usize;
                let hi = s_hi as usize;
                if fm.kind == SWIN_COUNT_STAR {
                    self.put(
                        self.lo + i,
                        f,
                        CSiftWinVal::from_i64((hi - lo + 1) as i64),
                        false,
                    );
                    continue;
                }
                if fm.kind == SWIN_FIRST_VALUE {
                    self.put_arg(self.lo + i, f, fm, perm[lo] as usize);
                    continue;
                }
                if flt
                    && (fm.kind == SWIN_SUM || fm.kind == SWIN_AVG)
                    && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
                {
                    let mut fs = WinFold::default();
                    for &row in &perm[lo..=hi] {
                        if !self.fold_row_checked(f, fm, &mut fs, row as usize, err) {
                            return false;
                        }
                    }
                    let mut v = CSiftWinVal::default();
                    let mut ok = true;
                    let have = snapshot(fm, &fs, &mut v, &mut ok);
                    self.put(self.lo + i, f, v, !have);
                    continue;
                }
                if win_hi < lo {
                    s = WinFold::default();
                    dq_head = 0;
                    dq_tail = 0;
                    win_lo = lo;
                    win_hi = lo;
                }
                for k in win_hi..=hi {
                    win_hi = k + 1;
                    let row = perm[k] as usize;
                    if arg_null[row] != 0 {
                        continue;
                    }
                    if (fm.kind == SWIN_MIN || fm.kind == SWIN_MAX)
                        && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
                    {
                        let raw = arg_vals[row];
                        let cur = if flt {
                            CSiftWinVal::from_f64(f64::from_bits(raw as u64))
                        } else {
                            CSiftWinVal::from_i64(raw)
                        };
                        let is_min = fm.kind == SWIN_MIN;
                        while dq_tail > dq_head {
                            let back_k = dq[(dq_tail - 1) & 511];
                            let braw = arg_vals[perm[back_k] as usize];
                            let beats = if flt {
                                let c = f8_cmp(f64::from_bits(braw as u64), cur.as_f64());
                                if is_min { c >= 0 } else { c <= 0 }
                            } else if is_min {
                                cur.as_i64() <= braw
                            } else {
                                cur.as_i64() >= braw
                            };
                            if beats {
                                dq_tail -= 1;
                            } else {
                                break;
                            }
                        }
                        dq[dq_tail & 511] = k;
                        dq_tail += 1;
                        s.count += 1;
                    } else if !self.fold_row_checked(f, fm, &mut s, row, err) {
                        return false;
                    }
                }
                for k in win_lo..lo {
                    win_lo = k + 1;
                    let row = perm[k] as usize;
                    if arg_null[row] != 0 {
                        continue;
                    }
                    if fm.kind == SWIN_SUM || fm.kind == SWIN_AVG {
                        s.sum = s.sum.wrapping_sub(i128::from(arg_vals[row]) as u128);
                    } else if (fm.kind == SWIN_MIN || fm.kind == SWIN_MAX)
                        && dq_head < dq_tail
                        && dq[dq_head & 511] == k
                    {
                        dq_head += 1;
                    }
                    s.count -= 1;
                }
                let mut v = CSiftWinVal::default();
                let have = if (fm.kind == SWIN_MIN || fm.kind == SWIN_MAX)
                    && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
                {
                    if s.count > 0 {
                        let raw = arg_vals[perm[dq[dq_head & 511]] as usize];
                        v = if flt {
                            CSiftWinVal::from_f64(f64::from_bits(raw as u64))
                        } else {
                            CSiftWinVal::from_i64(raw)
                        };
                        true
                    } else {
                        false
                    }
                } else {
                    let Some((val, h)) = Self::snapshot_checked(fm, &s, err) else {
                        return false;
                    };
                    v = val;
                    h
                };
                self.put(self.lo + i, f, v, !have);
            }
            true
        }
    }
}
#[derive(Default)]
struct WinFold {
    count: u64,
    sum: u128,
    sum_f: f64,
    mm: CSiftWinVal,
}
fn snapshot(fm: &FuncMeta, s: &WinFold, v: &mut CSiftWinVal, ok: &mut bool) -> bool {
    *v = CSiftWinVal::default();
    if fm.kind == SWIN_COUNT_STAR || fm.kind == SWIN_COUNT {
        *v = CSiftWinVal::from_i64(s.count as i64);
        return true;
    }
    if s.count == 0 {
        return false;
    }
    let flt = fm.arg_type == SVEC_F64;
    if fm.kind == SWIN_SUM {
        if flt {
            *v = CSiftWinVal::from_f64(s.sum_f);
        } else {
            v.raw = [s.sum as u64, (s.sum >> 64) as u64];
        }
    } else if fm.kind == SWIN_AVG {
        if flt {
            *v = CSiftWinVal::from_f64(s.sum_f / (s.count as f64));
        } else {
            let sum = CSiftI128 {
                lo: s.sum as u64,
                hi: (s.sum >> 64) as i64,
            };
            *ok = unsafe {
                sift_win_avg_integer(
                    crate::win::stream_abi::CWinI128 {
                        lo: sum.lo,
                        hi: sum.hi,
                    },
                    s.count,
                    core::ptr::from_mut(v).cast(),
                )
            };
        }
    } else {
        *v = s.mm;
    }
    true
}
pub unsafe extern "C" fn sift_par_win_run(
    sp: *const CSiftParWinSpec,
    it: *const CSiftParWinItem,
    err: *mut sift_abi::handles::SiftErr,
) -> bool {
    unsafe {
        let (spec, item) = (&*sp, &*it);
        for i in 0..(item.nparts as usize) {
            let lo = (*item.pstart.add(i)) as usize;
            let hi = (*item.pstart.add(i + 1)) as usize;
            let p = Part {
                sp: spec,
                it: item,
                lo,
                hi,
            };
            p.order_partition();
            p.mark_peers();
            for f in 0..(spec.nfuncs as usize) {
                let fm = FuncMeta::load(spec.func, f);
                if fm.kind <= SWIN_DENSE_RANK {
                    p.run_ranks(f, &fm);
                } else if fm.rows_frame {
                    if !p.run_framed_rows_bounded(f, &fm, err.cast()) {
                        return false;
                    }
                } else if fm.kind <= SWIN_FIRST_VALUE {
                    p.run_shifted(f, &fm);
                } else {
                    if !p.run_framed(f, &fm, err.cast()) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
