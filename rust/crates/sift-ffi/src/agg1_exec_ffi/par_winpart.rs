//! Live C-ABI exports for `src/agg/par/winpart.h`, replacing `src/agg/par/winpart.c` (554 LOC).
//!
//! 100% pure Rust compute-thread window partition sorting and window function evaluation:
//! zero PG allocations, zero `ereport`, zero C shell needed.

use crate::core_runtime::shm_par::sift_err_fill;
use crate::r3_aex_ffi::window_abi::SIFT_WIN_FRAME_UNBOUNDED;
use crate::r3_aex_ffi::window_abi::SIFT_WIN_MAX_OFFSET;
use crate::r3_aex_ffi::window_abi::SWIN_AVG;
use crate::r3_aex_ffi::window_abi::SWIN_COUNT;
use crate::r3_aex_ffi::window_abi::SWIN_COUNT_STAR;
use crate::r3_aex_ffi::window_abi::SWIN_DENSE_RANK;
use crate::r3_aex_ffi::window_abi::SWIN_FIRST_VALUE;
use crate::r3_aex_ffi::window_abi::SWIN_LAG;
use crate::r3_aex_ffi::window_abi::SWIN_LEAD;
use crate::r3_aex_ffi::window_abi::SWIN_MAX;
use crate::r3_aex_ffi::window_abi::SWIN_MIN;
use crate::r3_aex_ffi::window_abi::SWIN_RANK;
use crate::r3_aex_ffi::window_abi::SWIN_ROW_NUMBER;
use crate::r3_aex_ffi::window_abi::SWIN_SUM;
use crate::r3_aex_ffi::window_abi::sift_win_avg_integer;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::float::f8_cmp;

use crate::agg_exec_f2_ffi::{CSiftI128, SVEC_F64, SVEC_I32, SVEC_I64};
use crate::c_host::sift_host_limit_get;

use super::abi::CSiftWinFuncSpec;

const RUN_LEN: usize = 8;

const SIFT_ERR_CORRUPT: u32 = 1;
pub(crate) const SIFT_ERR_SERIAL: u32 = 7;

/// C-ABI mirror of `SiftParWinKey` (`src/agg/par/winpart.h`, size 3).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParWinKey {
    pub desc: bool,
    pub nulls_first: bool,
    pub f64_key: bool,
}

/// C-ABI mirror of `SiftParWinSpec` (`src/agg/par/winpart.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParWinSpec {
    pub n_ord: c_int,
    pub ord: *const CSiftParWinKey,
    pub nfuncs: c_int,
    pub func: *const u8,
}

/// C-ABI mirror of `SiftWinVal` (`src/agg/window.h`, size 16, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVal {
    pub words: [u64; 2],
}

impl CSiftWinVal {
    #[inline]
    fn from_i64(x: i64) -> Self {
        Self {
            words: [x as u64, 0],
        }
    }

    #[inline]
    fn from_f64(x: f64) -> Self {
        Self {
            words: [x.to_bits(), 0],
        }
    }

    #[inline]
    fn as_i64(self) -> i64 {
        self.words[0] as i64
    }

    #[inline]
    fn as_f64(self) -> f64 {
        f64::from_bits(self.words[0])
    }
}

/// C-ABI mirror of `SiftParWinItem` (`src/agg/par/winpart.h`, size 104).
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
        // SAFETY: `base` points to an array of `CSiftWinFuncSpec` covering `f`.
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
            default_val: CSiftWinVal {
                words: p.default_val,
            },
        }
    }
}

/// Checks whether a window function is supported by the parallel partition runner (`sift_par_win_func_ok`).
///
/// # Safety
/// `fn_raw` must be a valid `SiftWinFuncSpec *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_win_func_ok(fn_raw: *const c_void) -> bool {
    // SAFETY: reads `SiftWinFuncSpec`.
    let fm = unsafe { FuncMeta::load(fn_raw.cast(), 0) };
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
            // SAFETY: reads `win_offset` limit.
            let lim =
                unsafe { sift_host_limit_get(c"win_offset".as_ptr(), SIFT_WIN_MAX_OFFSET) } as u32;
            fm.offset <= lim && (flt || fm.arg_type == SVEC_I32 || fm.arg_type == SVEC_I64)
        }
        _ => flt || fm.arg_type == SVEC_I32 || fm.arg_type == SVEC_I64,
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
        // SAFETY: `sp.ord` covers `k`; `it.ord[k]` and `it.ord_null[k]` cover `a` and `b`.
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
            // SAFETY: `k < n_ord`.
            let r = unsafe { self.key_cmp(k, a, b) };
            if r != 0 {
                return r;
            }
        }
        0
    }

    unsafe fn insertion_sort(&self, v: *mut u32, n: usize) {
        for i in 1..n {
            // SAFETY: `v` covers `n`.
            let x = unsafe { *v.add(i) };
            let mut j = i;
            // SAFETY: compares adjacent elements within `v[0..n]`.
            while j > 0 && unsafe { self.row_cmp(*v.add(j - 1) as usize, x as usize) } > 0 {
                // SAFETY: shifts element right.
                unsafe { *v.add(j) = *v.add(j - 1) };
                j -= 1;
            }
            // SAFETY: writes `x` into sorted position.
            unsafe { *v.add(j) = x };
        }
    }

    unsafe fn merge(&self, src: *const u32, dst: *mut u32, lo: usize, mid: usize, hi: usize) {
        let mut i = lo;
        let mut j = mid;
        let mut o = lo;
        while i < mid && j < hi {
            // SAFETY: `src` covers `lo..hi`.
            let take_j = unsafe { self.row_cmp(*src.add(j) as usize, *src.add(i) as usize) } < 0;
            // SAFETY: writes merged element.
            unsafe {
                *dst.add(o) = if take_j {
                    let val = *src.add(j);
                    j += 1;
                    val
                } else {
                    let val = *src.add(i);
                    i += 1;
                    val
                };
            }
            o += 1;
        }
        while i < mid {
            // SAFETY: copies remaining left run.
            unsafe { *dst.add(o) = *src.add(i) };
            i += 1;
            o += 1;
        }
        while j < hi {
            // SAFETY: copies remaining right run.
            unsafe { *dst.add(o) = *src.add(j) };
            j += 1;
            o += 1;
        }
    }

    unsafe fn sort_rows(&self, v: *mut u32, tmp: *mut u32, n: usize) {
        let mut i = 0usize;
        while i < n {
            // SAFETY: sorts run of at most `RUN_LEN`.
            unsafe { self.insertion_sort(v.add(i), RUN_LEN.min(n - i)) };
            i += RUN_LEN;
        }
        let mut from = v;
        let mut to = tmp;
        let mut width = RUN_LEN;
        while width < n {
            let mut lo = 0usize;
            while lo < n {
                // SAFETY: merges adjacent runs.
                unsafe { self.merge(from, to, lo, (lo + width).min(n), (lo + 2 * width).min(n)) };
                lo += 2 * width;
            }
            core::mem::swap(&mut from, &mut to);
            width *= 2;
        }
        if from != v {
            // SAFETY: copies final sorted permutation back into `v`.
            unsafe { ptr::copy_nonoverlapping(from, v, n) };
        }
    }

    unsafe fn order_partition(&self) {
        for i in self.lo..self.hi {
            // SAFETY: `perm` covers `lo..hi`.
            unsafe { *self.it.perm.add(i) = i as u32 };
        }
        let mut sorted = true;
        if self.sp.n_ord > 0 {
            for i in (self.lo + 1)..self.hi {
                // SAFETY: checks if already sorted.
                if unsafe { self.row_cmp(i - 1, i) } > 0 {
                    sorted = false;
                    break;
                }
            }
        }
        if !sorted {
            // SAFETY: sorts partition slice `[lo..hi)`.
            unsafe {
                self.sort_rows(
                    self.it.perm.add(self.lo),
                    self.it.tmp.add(self.lo),
                    self.hi - self.lo,
                );
            }
        }
        for o in self.lo..self.hi {
            // SAFETY: writes `otag[o] = tag[perm[o]]`.
            unsafe {
                let r = *self.it.perm.add(o) as usize;
                *self.it.otag.add(o) = *self.it.tag.add(r);
            }
        }
    }

    unsafe fn mark_peers(&self) {
        // SAFETY: `peer` covers `lo..hi`.
        unsafe { *self.it.peer.add(self.lo) = 1 };
        for o in (self.lo + 1)..self.hi {
            let mut differs = 0u8;
            // SAFETY: compares adjacent sorted rows across order keys.
            let prev = unsafe { *self.it.perm.add(o - 1) } as usize;
            // SAFETY: reads `perm[o]`.
            let cur = unsafe { *self.it.perm.add(o) } as usize;
            for k in 0..(self.sp.n_ord as usize) {
                // SAFETY: compares key `k`.
                if unsafe { self.key_cmp(k, prev, cur) } != 0 {
                    differs = 1;
                    break;
                }
            }
            // SAFETY: writes `peer[o]`.
            unsafe { *self.it.peer.add(o) = differs };
        }
    }

    #[inline]
    unsafe fn put(&self, o: usize, f: usize, v: CSiftWinVal, null: bool) {
        let idx = o * (self.sp.nfuncs as usize) + f;
        // SAFETY: `res` and `res_nulls` cover `n * nfuncs`.
        unsafe {
            *self.it.res.add(idx) = v;
            *self.it.res_nulls.add(idx) = null;
        }
    }

    #[inline]
    unsafe fn put_arg(&self, o: usize, f: usize, fm: &FuncMeta, row: usize) {
        // SAFETY: `arg_null[f]` and `arg[f]` cover `row`.
        let is_null = unsafe { *(*self.it.arg_null.add(f)).add(row) } != 0;
        let val = if is_null {
            CSiftWinVal::default()
        } else {
            // SAFETY: reads `arg[f][row]`.
            let x = unsafe { *(*self.it.arg.add(f)).add(row) };
            if fm.arg_type == SVEC_F64 {
                CSiftWinVal::from_f64(f64::from_bits(x as u64))
            } else {
                CSiftWinVal::from_i64(x)
            }
        };
        // SAFETY: writes output.
        unsafe { self.put(o, f, val, is_null) };
    }

    unsafe fn run_ranks(&self, f: usize, fm: &FuncMeta) {
        let mut rank = 0i64;
        let mut dense = 0i64;
        for o in self.lo..self.hi {
            // SAFETY: reads `peer[o]`.
            if unsafe { *self.it.peer.add(o) } != 0 {
                rank = (o - self.lo) as i64 + 1;
                dense += 1;
            }
            let val = match fm.kind {
                SWIN_ROW_NUMBER => (o - self.lo) as i64 + 1,
                SWIN_RANK => rank,
                _ => dense,
            };
            // SAFETY: writes output.
            unsafe { self.put(o, f, CSiftWinVal::from_i64(val), false) };
        }
    }

    unsafe fn run_shifted(&self, f: usize, fm: &FuncMeta) {
        for o in self.lo..self.hi {
            let at = o - self.lo;
            // SAFETY: reads `perm` within `lo..hi`.
            unsafe {
                if fm.kind == SWIN_FIRST_VALUE {
                    self.put_arg(o, f, fm, *self.it.perm.add(self.lo) as usize);
                } else if fm.offset == 0 {
                    self.put_arg(o, f, fm, *self.it.perm.add(o) as usize);
                } else if fm.kind == SWIN_LAG {
                    if at >= fm.offset as usize {
                        self.put_arg(o, f, fm, *self.it.perm.add(o - fm.offset as usize) as usize);
                    } else {
                        self.put(
                            o,
                            f,
                            if fm.has_default {
                                fm.default_val
                            } else {
                                CSiftWinVal::default()
                            },
                            !fm.has_default,
                        );
                    }
                } else if (o as u64) + u64::from(fm.offset) < self.hi as u64 {
                    self.put_arg(o, f, fm, *self.it.perm.add(o + fm.offset as usize) as usize);
                } else {
                    self.put(
                        o,
                        f,
                        if fm.has_default {
                            fm.default_val
                        } else {
                            CSiftWinVal::default()
                        },
                        !fm.has_default,
                    );
                }
            }
        }
    }

    unsafe fn fold_row(&self, f: usize, fm: &FuncMeta, s: &mut WinFold, row: usize) -> bool {
        if fm.kind == SWIN_COUNT_STAR {
            s.count += 1;
            return true;
        }
        // SAFETY: reads `arg_null[f][row]`.
        if unsafe { *(*self.it.arg_null.add(f)).add(row) } != 0 {
            return true;
        }
        // SAFETY: reads `arg[f][row]`.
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
            crate::r3_aex_ffi::window_exec::win_minmax_update_words(
                &mut s.mm.words,
                s.count,
                x.words,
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
        // SAFETY: folds row `row`.
        if !unsafe { self.fold_row(f, fm, s, row) } {
            // SAFETY: fills `SiftErr`.
            unsafe {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_SERIAL,
                    0,
                    0,
                    c"a float8 sum overflows: the backend raises it".as_ptr(),
                );
            }
            return false;
        }
        true
    }

    unsafe fn snapshot_checked(
        fm: &FuncMeta,
        s: &WinFold,
        err: *mut c_void,
    ) -> Option<(CSiftWinVal, bool)> {
        let mut v = CSiftWinVal::default();
        let mut ok = true;
        // SAFETY: snapshots accumulator.
        let have = unsafe { snapshot(fm, s, &mut v, &mut ok) };
        if !ok {
            // SAFETY: fills `SiftErr`.
            unsafe {
                sift_err_fill(
                    err.cast(),
                    SIFT_ERR_CORRUPT,
                    0,
                    0,
                    c"the average of integers does not fit".as_ptr(),
                );
            }
            return None;
        }
        Some((v, have))
    }

    unsafe fn run_framed(&self, f: usize, fm: &FuncMeta, err: *mut c_void) -> bool {
        let mut s = WinFold::default();
        let mut o = self.lo;
        while o < self.hi {
            let mut to = o + 1;
            if fm.range_frame {
                // SAFETY: scans peer group end.
                while to < self.hi && unsafe { *self.it.peer.add(to) } == 0 {
                    to += 1;
                }
            }
            let end_fold = if fm.range_frame { to } else { o + 1 };
            for r in o..end_fold {
                // SAFETY: reads `perm[r]` and folds row.
                let row = unsafe { *self.it.perm.add(r) } as usize;
                // SAFETY: checks float8 sum overflow.
                if !unsafe { self.fold_row_checked(f, fm, &mut s, row, err) } {
                    return false;
                }
            }
            // SAFETY: snapshots accumulator.
            let Some((v, have)) = (unsafe { Self::snapshot_checked(fm, &s, err) }) else {
                return false;
            };
            for r in o..to {
                // SAFETY: writes output.
                unsafe { self.put(r, f, v, !have) };
            }
            o = to;
        }
        true
    }

    unsafe fn run_framed_rows_bounded(&self, f: usize, fm: &FuncMeta, err: *mut c_void) -> bool {
        let flt = fm.arg_type == SVEC_F64;
        let plen = self.hi - self.lo;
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
                    // SAFETY: writes 0 count.
                    unsafe { self.put(self.lo + i, f, CSiftWinVal::from_i64(0), false) };
                } else {
                    // SAFETY: writes NULL.
                    unsafe { self.put(self.lo + i, f, CSiftWinVal::default(), true) };
                }
                continue;
            }
            let lo = s_lo as usize;
            let hi = s_hi as usize;
            if fm.kind == SWIN_COUNT_STAR {
                // SAFETY: writes window length.
                unsafe {
                    self.put(
                        self.lo + i,
                        f,
                        CSiftWinVal::from_i64((hi - lo + 1) as i64),
                        false,
                    );
                }
                continue;
            }
            if fm.kind == SWIN_FIRST_VALUE {
                // SAFETY: reads `perm[lo + lo]` and writes `arg`.
                let row = unsafe { *self.it.perm.add(self.lo + lo) } as usize;
                // SAFETY: writes output.
                unsafe { self.put_arg(self.lo + i, f, fm, row) };
                continue;
            }
            if flt
                && (fm.kind == SWIN_SUM || fm.kind == SWIN_AVG)
                && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
            {
                let mut fs = WinFold::default();
                for k in lo..=hi {
                    // SAFETY: reads `perm[self.lo + k]`.
                    let row = unsafe { *self.it.perm.add(self.lo + k) } as usize;
                    // SAFETY: folds row `row`.
                    if !unsafe { self.fold_row_checked(f, fm, &mut fs, row, err) } {
                        return false;
                    }
                }
                let mut v = CSiftWinVal::default();
                let mut ok = true;
                // SAFETY: snapshots accumulator.
                let have = unsafe { snapshot(fm, &fs, &mut v, &mut ok) };
                // SAFETY: writes output.
                unsafe { self.put(self.lo + i, f, v, !have) };
                continue;
            }
            if win_hi < lo {
                s = WinFold::default();
                dq_head = 0;
                dq_tail = 0;
                win_lo = lo;
                win_hi = lo;
            }
            while win_hi <= hi {
                let k = win_hi;
                win_hi += 1;
                // SAFETY: reads `perm[self.lo + k]`.
                let row = unsafe { *self.it.perm.add(self.lo + k) } as usize;
                // SAFETY: reads `arg_null[f][row]`.
                if unsafe { *(*self.it.arg_null.add(f)).add(row) } != 0 {
                    continue;
                }
                if (fm.kind == SWIN_MIN || fm.kind == SWIN_MAX)
                    && fm.frame_start != SIFT_WIN_FRAME_UNBOUNDED
                {
                    // SAFETY: reads `arg[f][row]`.
                    let raw = unsafe { *(*self.it.arg.add(f)).add(row) };
                    let cur = if flt {
                        CSiftWinVal::from_f64(f64::from_bits(raw as u64))
                    } else {
                        CSiftWinVal::from_i64(raw)
                    };
                    let is_min = fm.kind == SWIN_MIN;
                    while dq_tail > dq_head {
                        let back_k = dq[(dq_tail - 1) & 511];
                        // SAFETY: reads `perm` and `arg` for back of deque.
                        let br = unsafe { *self.it.perm.add(self.lo + back_k) } as usize;
                        // SAFETY: reads `arg[f][br]`.
                        let braw = unsafe { *(*self.it.arg.add(f)).add(br) };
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
                } else {
                    // SAFETY: folds row `row`.
                    if !unsafe { self.fold_row_checked(f, fm, &mut s, row, err) } {
                        return false;
                    }
                }
            }
            while win_lo < lo {
                let k = win_lo;
                win_lo += 1;
                // SAFETY: reads `perm[self.lo + k]`.
                let row = unsafe { *self.it.perm.add(self.lo + k) } as usize;
                // SAFETY: reads `arg_null[f][row]`.
                if unsafe { *(*self.it.arg_null.add(f)).add(row) } != 0 {
                    continue;
                }
                if fm.kind == SWIN_SUM || fm.kind == SWIN_AVG {
                    // SAFETY: reads `arg[f][row]`.
                    let raw = unsafe { *(*self.it.arg.add(f)).add(row) };
                    s.sum = s.sum.wrapping_sub(i128::from(raw) as u128);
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
                    // SAFETY: reads front of deque.
                    let front_row =
                        unsafe { *self.it.perm.add(self.lo + dq[dq_head & 511]) } as usize;
                    // SAFETY: reads `arg[f][front_row]`.
                    let raw = unsafe { *(*self.it.arg.add(f)).add(front_row) };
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
                // SAFETY: snapshots accumulator.
                let Some((val, h)) = (unsafe { Self::snapshot_checked(fm, &s, err) }) else {
                    return false;
                };
                v = val;
                h
            };
            // SAFETY: writes output.
            unsafe { self.put(self.lo + i, f, v, !have) };
        }
        true
    }
}

#[derive(Default)]
struct WinFold {
    count: u64,
    sum: u128,
    sum_f: f64,
    mm: CSiftWinVal,
}

unsafe fn snapshot(fm: &FuncMeta, s: &WinFold, v: &mut CSiftWinVal, ok: &mut bool) -> bool {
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
            v.words = [s.sum as u64, (s.sum >> 64) as u64];
        }
    } else if fm.kind == SWIN_AVG {
        if flt {
            *v = CSiftWinVal::from_f64(s.sum_f / (s.count as f64));
        } else {
            let sum = CSiftI128 {
                lo: s.sum as u64,
                hi: (s.sum >> 64) as i64,
            };
            // SAFETY: computes exact integer average into `v`.
            *ok = unsafe {
                sift_win_avg_integer(
                    crate::r3_aex_ffi::window_abi::CWinI128 {
                        lo: sum.lo,
                        hi: sum.hi,
                    },
                    s.count,
                    (v as *mut CSiftWinVal).cast(),
                )
            };
        }
    } else {
        *v = s.mm;
    }
    true
}

/// Runs window functions across all partitions in `it` (`sift_par_win_run`).
///
/// # Safety
/// `sp`, `it`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_win_run(
    sp: *const CSiftParWinSpec,
    it: *const CSiftParWinItem,
    err: *mut c_void,
) -> bool {
    // SAFETY: `sp` and `it` are valid.
    let spec = unsafe { &*sp };
    // SAFETY: `it` is valid.
    let item = unsafe { &*it };
    for i in 0..(item.nparts as usize) {
        // SAFETY: `item.pstart` covers `nparts + 1`.
        let lo = unsafe { *item.pstart.add(i) } as usize;
        // SAFETY: reads `pstart[i + 1]`.
        let hi = unsafe { *item.pstart.add(i + 1) } as usize;
        let p = Part {
            sp: spec,
            it: item,
            lo,
            hi,
        };
        // SAFETY: sorts and marks peers for partition `[lo..hi)`.
        unsafe {
            p.order_partition();
            p.mark_peers();
        }
        for f in 0..(spec.nfuncs as usize) {
            // SAFETY: reads `spec.func[f]`.
            let fm = unsafe { FuncMeta::load(spec.func, f) };
            if fm.kind <= SWIN_DENSE_RANK {
                // SAFETY: evaluates ranking function.
                unsafe { p.run_ranks(f, &fm) };
            } else if fm.rows_frame {
                // SAFETY: evaluates bounded ROWS frame.
                if !unsafe { p.run_framed_rows_bounded(f, &fm, err) } {
                    return false;
                }
            } else if fm.kind <= SWIN_FIRST_VALUE {
                // SAFETY: evaluates LAG/LEAD/FIRST_VALUE.
                unsafe { p.run_shifted(f, &fm) };
            } else {
                // SAFETY: evaluates RANGE/unbounded frame.
                if !unsafe { p.run_framed(f, &fm, err) } {
                    return false;
                }
            }
        }
    }
    true
}
